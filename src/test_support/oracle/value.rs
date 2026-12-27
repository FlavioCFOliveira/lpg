//! The value rules of the reference evaluator (rmp #467): equality, the
//! comparisons, the total order, arithmetic and the functions, written from
//! the specification (TS-20, TS-21) and checked against Neo4j by the
//! differential runner (rmp #468).
//!
//! Nothing here calls the comparison, arithmetic or function code of
//! `src/types` or `src/query`; [`Value`] and jiff's civil types only hold
//! data, and jiff's time-zone database is the one source of zone offsets.

use std::cmp::Ordering;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use num_bigint::BigInt;

use super::ast::{Cmp, Form, Fun, Math, Op, Side};
use crate::types::numeric::{Num, Numeric};
use crate::types::{Decimal, IsoDuration, Value, ZonedDateTime, ZonedTime};

/// Why the reference has no rows to compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The statement fails with this GQLSTATUS.
    Code(&'static str),
    /// The specification leaves the result open, or it is too large to
    /// compute here; the reason is counted.
    Skip(&'static str),
}

pub(crate) type Eval<T> = Result<T, Fault>;

pub(crate) const OVERFLOW: Fault = Fault::Code("22003");
pub(crate) const DIVISION: Fault = Fault::Code("22012");
pub(crate) const TYPE: Fault = Fault::Code("22G03");
const DURATION_RANGE: Fault = Fault::Code("22015");

/// A date outside the years −9999 to 9999, which Neo4j has.
fn date_range() -> Fault {
    if neo4j() {
        Fault::Skip("a date outside the years −9999 to 9999")
    } else {
        Fault::Code("22008")
    }
}

thread_local! {
    static NEO4J: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Under [`as_neo4j_by_row`].
    static BY_ROW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Why Neo4j's answer is not determined, once a comparison met such a
    /// case.
    static NEO4J_OPEN: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with the rules of Neo4j where lpg's differ by a recorded
/// decision (TS-30, "Differential with Neo4j", lists them with their
/// reasons). A difference between the two is accepted only when the
/// reference gives Neo4j's answer this way.
pub(crate) fn as_neo4j<T>(f: impl FnOnce() -> Eval<T>) -> Eval<T> {
    NEO4J.set(true);
    NEO4J_OPEN.set(None);
    let r = f();
    NEO4J.set(false);
    if let Some(why) = NEO4J_OPEN.get() {
        return Err(Fault::Skip(why));
    }
    r
}

/// [`as_neo4j`] for a plan without an `Eager` between the items of a `SET`:
/// each row carries out all of them before the next row (rmp #664).
pub(crate) fn as_neo4j_by_row<T>(f: impl FnOnce() -> Eval<T>) -> Eval<T> {
    BY_ROW.set(true);
    let r = as_neo4j(f);
    BY_ROW.set(false);
    r
}

/// Whether [`as_neo4j_by_row`] runs.
pub(super) fn by_row() -> bool {
    BY_ROW.get()
}

/// Neo4j does not compute the columns of an `EXISTS` (observed), so an error
/// of one is not an error of its statement.
pub(crate) const COLUMNS: &str = "a failing column of an EXISTS";

/// Under [`as_neo4j`]: Neo4j's answer is not determined, for the reason `why`.
pub(super) fn open_in_neo4j(why: &'static str) {
    if neo4j() {
        NEO4J_OPEN.set(Some(why));
    }
}

pub(crate) fn neo4j() -> bool {
    NEO4J.get()
}

const DAY: i64 = 86_400;
const MONTH: i64 = 2_629_746;
const BILLION: i64 = 1_000_000_000;

/// The exact order of an integer and a float; `None` for NaN.
fn int_float(i: i64, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f >= 9_223_372_036_854_775_808.0 {
        return Some(Ordering::Less);
    }
    if f < -9_223_372_036_854_775_808.0 {
        return Some(Ordering::Greater);
    }
    if f == -9_223_372_036_854_775_808.0 && i == i64::MIN && neo4j() {
        // Neo4j finds the two properties both equal and the float the
        // less; of the two literals it is not the less (observed).
        NEO4J_OPEN.set(Some("the least integer and the float equal to it"));
    }
    let whole = f.trunc();
    Some(
        i.cmp(&(whole as i64))
            .then(0.0f64.partial_cmp(&(f - whole)).unwrap()),
    )
}

/// The exact value of a finite number, as a numerator and a denominator above
/// zero.
pub(super) fn ratio(v: &Value) -> Option<(BigInt, BigInt)> {
    let scaled = |sig: BigInt, exp: i64| {
        let power = BigInt::from(1) << exp.unsigned_abs();
        if exp < 0 {
            (sig, power)
        } else {
            (sig * power, BigInt::from(1))
        }
    };
    Some(match v {
        Value::Int(i) => ((*i).into(), 1.into()),
        Value::Float(f) if f.is_finite() => {
            // IEEE 754 binary64: 52 bits of fraction, 11 of exponent.
            let bits = f.to_bits();
            let fraction = (bits & ((1 << 52) - 1)) as i64;
            let field = (bits >> 52 & 0x7ff) as i64;
            let sig = if field == 0 {
                fraction
            } else {
                fraction | 1 << 52
            };
            let sig = if f.is_sign_negative() { -sig } else { sig };
            scaled(sig.into(), field.max(1) - 1075)
        }
        Value::Numeric(n) => match &n.0 {
            Num::Int(i) => (i.clone(), 1.into()),
            Num::Decimal(d) => {
                let ten = BigInt::from(10);
                (d.unscaled().into(), ten.pow(u32::from(d.scale())))
            }
            Num::Float(w) => {
                let sig = BigInt::from(w.sig().clone());
                scaled(if w.is_negative() { -sig } else { sig }, w.exp())
            }
        },
        _ => return None,
    })
}

pub(super) fn is_integer(v: &Value) -> bool {
    match v {
        Value::Int(_) => true,
        Value::Numeric(n) => matches!(n.0, Num::Int(_)),
        _ => false,
    }
}

pub(super) fn is_decimal(v: &Value) -> bool {
    matches!(v, Value::Numeric(n) if matches!(n.0, Num::Decimal(_)))
}

/// The integer `n`, if INT256 or UINT256 holds it.
pub(super) fn integer(n: BigInt) -> Option<Value> {
    if let Ok(i) = i64::try_from(&n) {
        return Some(Value::Int(i));
    }
    let two = |bits: u32| BigInt::from(1) << bits;
    (-two(255) <= n && n < two(256)).then(|| Value::Numeric(Box::new(Numeric(Num::Int(n)))))
}

/// The decimal `n × 10^-scale`, if it has at most 38 digits.
pub(super) fn decimal(n: &BigInt, scale: u32) -> Option<Value> {
    let scale = u16::try_from(scale).ok()?;
    Decimal::new(i128::try_from(n).ok()?, scale).map(Value::from)
}

/// A decimal in digits, with its scale.
pub(super) fn digits(v: &Value) -> Option<String> {
    let Value::Numeric(n) = v else { return None };
    let Num::Decimal(d) = &n.0 else { return None };
    let scale = usize::from(d.scale());
    let all = format!("{:0>1$}", d.unscaled().unsigned_abs(), scale + 1);
    let (whole, part) = all.split_at(all.len() - scale);
    let sign = if d.unscaled() < 0 { "-" } else { "" };
    let point = if scale > 0 { "." } else { "" };
    Some(format!("{sign}{whole}{point}{part}"))
}

/// The FLOAT64 nearest to `n / d`, for `d` a power of ten: Rust reads a
/// decimal text with one rounding.
pub(super) fn from_ratio(n: &BigInt, d: &BigInt) -> f64 {
    let zeros = d.magnitude().to_string().len() - 1;
    format!("{n}e-{zeros}").parse().expect("a decimal text")
}

/// Whether `v` is an exact number beyond INT64 or a decimal.
fn is_wide(v: &Value) -> bool {
    matches!(v, Value::Numeric(_)) && (is_integer(v) || is_decimal(v))
}

/// The FLOAT64 nearest to the exact number `v`.
fn nearest_float(v: &Value) -> Value {
    let (n, d) = ratio(v).expect("an exact number");
    Value::Float(from_ratio(&n, &d))
}

/// `a op b` where one is an exact number beyond INT64 or a decimal.
fn exact(op: Op, a: &Value, b: &Value) -> Option<Eval<Value>> {
    let wide = |v: &Value| matches!(v, Value::Numeric(_));
    if !wide(a) && !wide(b) {
        return None;
    }
    let known = |v: &Value| is_integer(v) || is_decimal(v);
    if let (Value::Float(_), y) | (y, Value::Float(_)) = (a, b) {
        if !known(y) {
            return None;
        }
        let near = |v: &Value| match v {
            Value::Float(f) => Value::Float(*f),
            v => nearest_float(v),
        };
        return Some(arithmetic(op, &near(a), &near(b)));
    }
    if !known(a) || !known(b) {
        return None;
    }
    let scale = |v: &Value| match v {
        Value::Numeric(n) => match &n.0 {
            Num::Decimal(d) => u32::from(d.scale()),
            _ => 0,
        },
        _ => 0,
    };
    let ((n, d), (m, e)) = (ratio(a)?, ratio(b)?);
    if op == Op::Div && m == BigInt::ZERO {
        return Some(Err(DIVISION));
    }
    let (n, d) = match op {
        Op::Add => (n * &e + m * &d, d * e),
        Op::Sub => (n * &e - m * &d, d * e),
        Op::Mul => (n * m, d * e),
        Op::Div if m < BigInt::ZERO => (-n * e, -(d * m)),
        Op::Div => (n * e, d * m),
    };
    if !is_decimal(a) && !is_decimal(b) {
        return Some(integer(n / d).ok_or(OVERFLOW));
    }
    let scale = match op {
        Op::Add | Op::Sub => scale(a).max(scale(b)),
        Op::Mul => scale(a) + scale(b),
        Op::Div => (scale(a).max(scale(b)) + 6).min(38),
    };
    let n = super::typed::nearest(&(n * BigInt::from(10).pow(scale)), &d);
    Some(decimal(&n, scale).ok_or(OVERFLOW))
}

/// The exact order of two numbers; `None` with a NaN.
pub(crate) fn numbers(a: &Value, b: &Value) -> Option<Option<Ordering>> {
    Some(match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
        (Value::Int(x), Value::Float(y)) => int_float(*x, *y),
        (Value::Float(x), Value::Int(y)) => int_float(*y, *x).map(Ordering::reverse),
        (Value::Numeric(_), Value::Float(x)) | (Value::Float(x), Value::Numeric(_))
            if x.is_nan() =>
        {
            None
        }
        // An infinity is beyond every other number.
        (Value::Numeric(_), Value::Float(x)) if x.is_infinite() => 0.0f64.partial_cmp(x),
        (Value::Float(x), Value::Numeric(_)) if x.is_infinite() => x.partial_cmp(&0.0),
        (Value::Numeric(_), Value::Int(_) | Value::Float(_) | Value::Numeric(_))
        | (Value::Int(_) | Value::Float(_), Value::Numeric(_)) => {
            let (Some((n, d)), Some((m, e))) = (ratio(a), ratio(b)) else {
                unreachable!("a number without an exact value");
            };
            Some((n * e).cmp(&(m * d)))
        }
        _ => return None,
    })
}

/// The place of a type group in the total order (TS-21, "Group order").
pub(crate) fn group(v: &Value) -> u8 {
    match v {
        Value::Record(_) => 0,
        Value::Node(_) => 1,
        Value::Edge(_) => 2,
        Value::List(_) => 3,
        Value::Path(_) => 4,
        Value::Point(_) => 5,
        Value::ZonedDateTime(_) => 6,
        Value::LocalDateTime(_) => 7,
        Value::Date(_) => 8,
        Value::ZonedTime(_) => 9,
        Value::LocalTime(_) => 10,
        Value::Duration(_) => 11,
        Value::String(_) => 12,
        Value::Bytes(_) => 13,
        Value::Bool(_) => 14,
        Value::Int(_) | Value::Float(_) | Value::Numeric(_) => 15,
        Value::Graph(_) => 16,
        Value::Table(_) => 17,
        Value::Null => 18,
    }
}

fn day_nanos(t: Time) -> i64 {
    (i64::from(t.hour()) * 3600 + i64::from(t.minute()) * 60 + i64::from(t.second())) * BILLION
        + i64::from(t.subsec_nanosecond())
}

fn date_key(d: Date) -> (i16, i8, i8) {
    (d.year(), d.month(), d.day())
}

/// The links between the zone names the generator uses, from `backward` of
/// IANA tzdata 2026e.
fn canonical_zone(name: &str) -> &str {
    match name {
        "UTC" => "Etc/UTC",
        n => n,
    }
}

type ZonedKey = (i128, i32, bool, String);

fn zoned_key(z: &ZonedDateTime) -> ZonedKey {
    (
        z.zoned().timestamp().as_nanosecond(),
        z.zoned().offset().seconds(),
        z.zone_name().is_some(),
        z.zone_name()
            .map(canonical_zone)
            .unwrap_or_default()
            .to_owned(),
    )
}

fn duration_key(d: &IsoDuration) -> (i128, u32, i64, i64, i64) {
    (
        i128::from(d.months()) * i128::from(MONTH)
            + i128::from(d.days()) * i128::from(DAY)
            + i128::from(d.seconds()),
        d.nanos(),
        d.months(),
        d.days(),
        d.seconds(),
    )
}

fn float_total(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b)
        .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

const REPEATED: &str = "the two instants of a repeated local time";

/// Whether these are the two instants of a repeated local time in one named
/// zone. Neo4j finds them equal, and one of them the greater (observed).
fn repeated_local_time(a: &Value, b: &Value) -> bool {
    let (Value::ZonedDateTime(x), Value::ZonedDateTime(y)) = (a, b) else {
        return false;
    };
    x.zone_name().is_some()
        && x.zone_name() == y.zone_name()
        && x.zoned().datetime() == y.zoned().datetime()
        && x.zoned().offset() != y.zoned().offset()
}

/// Whether `DISTINCT` and grouping take the two rows of these pairs for one.
pub(crate) fn not_distinct<'a>(pairs: impl IntoIterator<Item = (&'a Value, &'a Value)>) -> bool {
    fn holds_nan(v: &Value) -> bool {
        match v {
            Value::Float(f) => f.is_nan(),
            Value::List(l) => l.iter().any(holds_nan),
            Value::Record(r) => r.iter().any(|(_, v)| holds_nan(v)),
            _ => false,
        }
    }
    let (mut nan, mut repeated) = (false, false);
    let one = pairs.into_iter().all(|(a, b)| {
        nan |= holds_nan(a);
        let twice = neo4j() && repeated_local_time(a, b);
        repeated |= twice;
        twice || total(a, b).is_eq()
    });
    if one && repeated {
        NEO4J_OPEN.set(Some(REPEATED));
        return false;
    }
    // Neo4j takes two NaNs for one only when they are one object of its
    // memory (`FloatingPointValue.equals`, observed): two stored ones are
    // two, those of one constant are one.
    if one && nan && neo4j() {
        NEO4J_OPEN.set(Some("DISTINCT or a group of several NaN"));
    }
    one
}

/// The total order of `ORDER BY`, `DISTINCT`, grouping, `MIN`, `MAX` and
/// index keys (TS-21).
pub(crate) fn total(a: &Value, b: &Value) -> Ordering {
    let nan = |v: &Value| matches!(v, Value::Float(f) if f.is_nan());
    match (a, b) {
        (
            Value::Int(_) | Value::Float(_) | Value::Numeric(_),
            Value::Int(_) | Value::Float(_) | Value::Numeric(_),
        ) => numbers(a, b)
            .unwrap()
            .unwrap_or_else(|| nan(a).cmp(&nan(b))),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Node(x), Value::Node(y)) | (Value::Edge(x), Value::Edge(y)) => x.cmp(y),
        (Value::Date(x), Value::Date(y)) => date_key(*x).cmp(&date_key(*y)),
        (Value::LocalTime(x), Value::LocalTime(y)) => day_nanos(*x).cmp(&day_nanos(*y)),
        (Value::LocalDateTime(x), Value::LocalDateTime(y)) => date_key(x.date())
            .cmp(&date_key(y.date()))
            .then(day_nanos(x.time()).cmp(&day_nanos(y.time()))),
        (Value::ZonedTime(x), Value::ZonedTime(y)) => zoned_time_key(x).cmp(&zoned_time_key(y)),
        (Value::ZonedDateTime(x), Value::ZonedDateTime(y)) => zoned_key(x).cmp(&zoned_key(y)),
        (Value::Duration(x), Value::Duration(y)) => duration_key(x).cmp(&duration_key(y)),
        (Value::String(x), Value::String(y)) => {
            let o = x.chars().cmp(y.chars());
            // Neo4j compares UTF-8 bytes or UTF-16 units, by the form it
            // holds each string in: a literal and `normalize` of it differ
            // (observed: `'𐐀' > '\u{FFFF}'`).
            if neo4j() && o != x.encode_utf16().cmp(y.encode_utf16()) {
                NEO4J_OPEN.set(Some("strings that Neo4j orders by their form"));
            }
            o
        }
        (Value::Bytes(x), Value::Bytes(y)) => x.iter().cmp(y.iter()),
        (Value::Path(x), Value::Path(y)) => x.iter().cmp(y.iter()),
        (Value::Point(x), Value::Point(y)) => {
            x.srid().code().cmp(&y.srid().code()).then_with(|| {
                x.coords()
                    .iter()
                    .zip(y.coords())
                    .map(|(p, q)| float_total(*p, *q))
                    .find(|o| o.is_ne())
                    .unwrap_or(Ordering::Equal)
            })
        }
        (Value::List(x), Value::List(y)) => x
            .iter()
            .zip(y.iter())
            .map(|(p, q)| total(p, q))
            .find(|o| o.is_ne())
            .unwrap_or_else(|| x.len().cmp(&y.len())),
        // The number of fields, their names, then their values.
        (Value::Record(_), Value::Record(_)) => {
            let (x, y) = (fields(a), fields(b));
            let names = |r: &[(String, Value)]| r.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
            let own = (x.len().cmp(&y.len())).then_with(|| names(&x).cmp(&names(&y)));
            (x.iter().zip(&y)).fold(own, |o, (p, q)| o.then_with(|| total(&p.1, &q.1)))
        }
        _ => group(a).cmp(&group(b)),
    }
}

/// The fields of a record, by name.
fn fields(v: &Value) -> Vec<(String, Value)> {
    let Value::Record(r) = v else { return vec![] };
    let mut out: Vec<(String, Value)> = r.iter().map(|(n, v)| (n.to_string(), v.clone())).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn zoned_time_key(t: &ZonedTime) -> (i64, i32) {
    (
        day_nanos(t.time()) - i64::from(t.offset_seconds()) * BILLION,
        t.offset_seconds(),
    )
}

/// `a = b`, `None` for UNKNOWN.
pub(crate) fn equal(a: &Value, b: &Value) -> Option<bool> {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::List(x), Value::List(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            let mut out = Some(true);
            for (p, q) in x.iter().zip(y.iter()) {
                match equal(p, q) {
                    Some(false) => return Some(false),
                    None => out = None,
                    Some(true) => {}
                }
            }
            out
        }
        (Value::Record(_), Value::Record(_)) => {
            let (x, y) = (fields(a), fields(b));
            if x.iter().map(|f| &f.0).ne(y.iter().map(|f| &f.0)) {
                return Some(false);
            }
            let parts: Vec<_> = x.iter().zip(&y).map(|(p, q)| equal(&p.1, &q.1)).collect();
            if parts.contains(&Some(false)) {
                return Some(false);
            }
            (!parts.contains(&None)).then_some(true)
        }
        _ if neo4j() && repeated_local_time(a, b) => {
            NEO4J_OPEN.set(Some(REPEATED));
            Some(false)
        }
        (Value::Point(x), Value::Point(y)) => {
            Some(x.srid() == y.srid() && x.coords().iter().zip(y.coords()).all(|(p, q)| p == q))
        }
        _ => match numbers(a, b) {
            Some(o) => Some(o == Some(Ordering::Equal)),
            None => Some(group(a) == group(b) && total(a, b).is_eq()),
        },
    }
}

/// How two values of one group compare: `None` for UNKNOWN. The rules are
/// those observed on Neo4j 2026.09.0 (rmp #474).
fn order(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::List(x), Value::List(y)) => {
            for (p, q) in x.iter().zip(y.iter()) {
                let o = order(p, q)?;
                if o.is_ne() {
                    return Some(o);
                }
            }
            Some(x.len().cmp(&y.len()))
        }
        _ if group(a) != group(b) => None,
        // The decision recorded in rmp #201. Neo4j orders them by its own
        // identifiers.
        (Value::Node(_) | Value::Edge(_) | Value::Path(_), _) if neo4j() => {
            if equal(a, b) == Some(true) {
                Some(Ordering::Equal)
            } else {
                NEO4J_OPEN.set(Some("the order of two elements"));
                None
            }
        }
        (Value::Node(_) | Value::Edge(_) | Value::Path(_), _) => None,
        (Value::Duration(_) | Value::Point(_), _) => {
            (equal(a, b) == Some(true)).then_some(Ordering::Equal)
        }
        _ => match numbers(a, b) {
            // Neo4j puts -0.0 before 0.0 and 0, which `=` finds equal to it
            // (observed); IEEE 754 has no such order.
            Some(Some(Ordering::Equal)) if neo4j() => {
                let zero =
                    |v: &Value| matches!(v, Value::Float(f) if *f == 0.0 && f.is_sign_negative());
                Some(zero(b).cmp(&zero(a)))
            }
            Some(o) => o,
            None => Some(total(a, b)),
        },
    }
}

/// Neo4j takes `NOT (a < b)` for `a >= b`, also where `a < b` is NULL: for
/// two equal durations or points, `NOT NULL` is then TRUE (observed; not
/// when `a < b` has a name first).
pub(crate) fn negated_order(a: &Value, b: &Value) {
    let unordered = matches!(a, Value::Duration(_) | Value::Point(_));
    if neo4j() && unordered && equal(a, b) == Some(true) {
        NEO4J_OPEN.set(Some("a negated order of equal durations or points"));
    }
}

/// `a op b`, `None` for UNKNOWN.
pub(crate) fn compare(op: Cmp, a: &Value, b: &Value) -> Option<bool> {
    let unordered = matches!(a, Value::Duration(_) | Value::Point(_));
    match op {
        Cmp::Eq => equal(a, b),
        Cmp::Ne => equal(a, b).map(|t| !t),
        // One of two numbers is a NaN.
        _ if numbers(a, b) == Some(None) => Some(false),
        Cmp::Lt | Cmp::Gt if unordered => None,
        Cmp::Lt => order(a, b).map(Ordering::is_lt),
        Cmp::Le => order(a, b).map(Ordering::is_le),
        Cmp::Gt => order(a, b).map(Ordering::is_gt),
        Cmp::Ge => order(a, b).map(Ordering::is_ge),
    }
}

/// Whether two values are the same value of the same type, bit for bit.
pub(crate) fn same(a: &Value, b: &Value) -> bool {
    let float = |x: f64, y: f64| x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan());
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => float(*x, *y),
        (Value::Point(x), Value::Point(y)) => {
            x.srid() == y.srid()
                && x.coords()
                    .iter()
                    .zip(y.coords())
                    .all(|(p, q)| float(*p, *q))
        }
        (Value::ZonedDateTime(x), Value::ZonedDateTime(y)) => {
            x.zoned().timestamp() == y.zoned().timestamp()
                && x.zoned().offset() == y.zoned().offset()
                && x.zone_name() == y.zone_name()
        }
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| same(p, q))
        }
        (Value::Int(_), Value::Float(_)) | (Value::Float(_), Value::Int(_)) => false,
        (Value::Record(_), Value::Record(_)) => {
            let (x, y) = (fields(a), fields(b));
            x.len() == y.len()
                && x.iter()
                    .zip(&y)
                    .all(|(p, q)| p.0 == q.0 && same(&p.1, &q.1))
        }
        // The scale of a decimal is part of it.
        (Value::Numeric(_), _) | (_, Value::Numeric(_)) => {
            is_decimal(a) == is_decimal(b)
                && digits(a) == digits(b)
                && matches!((ratio(a), ratio(b)), (Some(x), Some(y)) if x == y)
        }
        _ => group(a) == group(b) && total(a, b).is_eq(),
    }
}

pub(crate) fn as_float(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

/// A duration, or 22015.
fn duration(months: i128, days: i128, seconds: i128, nanos: i128) -> Eval<Value> {
    let billion = i128::from(BILLION);
    let seconds = seconds + nanos.div_euclid(billion);
    let nanos = nanos.rem_euclid(billion);
    let part = |x: i128| i64::try_from(x).map_err(|_| DURATION_RANGE);
    let (m, d, s) = (part(months)?, part(days)?, part(seconds)?);
    let dated = months * i128::from(MONTH);
    part(dated)?;
    part(days * i128::from(DAY))?;
    part(dated + days * i128::from(DAY))?;
    part(dated + days * i128::from(DAY) + seconds)?;
    IsoDuration::new(m, d, s, nanos as i64)
        .map(Value::from)
        .ok_or(DURATION_RANGE)
}

fn parts(d: &IsoDuration) -> [i128; 4] {
    [
        d.months().into(),
        d.days().into(),
        d.seconds().into(),
        d.nanos().into(),
    ]
}

/// A duration of fractional components: the fraction of each goes to the
/// next smaller unit, and each is cut toward zero.
pub(crate) fn from_fractions(c: [f64; 4]) -> Eval<Value> {
    // Neo4j takes a NaN for 0, and it passes to the smaller units; the range
    // check below refuses an infinity (`DurationValue.approximate`, studied
    // only).
    if c.iter().any(|x| !x.is_finite()) && !neo4j() {
        return Err(DURATION_RANGE);
    }
    // Through nanoseconds: the order of the operations decides the last
    // bit, and this one gives Neo4j's results (observed).
    let nanos_of = |seconds: i64| seconds as f64 * BILLION as f64;
    let days = c[1] + c[0].fract() * nanos_of(MONTH) / nanos_of(DAY);
    let seconds = c[2] + days.fract() * nanos_of(DAY) / BILLION as f64;
    let nanos = c[3] + seconds.fract() * BILLION as f64;
    for x in [c[0], days, seconds, nanos] {
        if x.abs() >= 9.3e18 {
            return Err(DURATION_RANGE);
        }
    }
    // 2^63 stands for the largest INT64, which a float rounds to it.
    let whole = |x: f64| match x.trunc() {
        9_223_372_036_854_775_808.0 => i128::from(i64::MAX),
        x => x as i128,
    };
    duration(whole(c[0]), whole(days), whole(seconds), whole(nanos))
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`, public
/// domain).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The inverse (`civil_from_days`, public domain).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn epoch_day(d: Date) -> i64 {
    days_from_civil(d.year().into(), d.month().into(), d.day().into())
}

fn date_of(y: i64, m: i64, d: i64) -> Eval<Date> {
    if !(-9999..=9999).contains(&y) {
        return Err(date_range());
    }
    Date::new(y as i16, m as i8, d as i8).map_err(|_| date_range())
}

fn add_months(d: Date, months: i64) -> Eval<Date> {
    let total = i128::from(d.year()) * 12 + i128::from(d.month() - 1) + i128::from(months);
    let y = i64::try_from(total.div_euclid(12)).map_err(|_| date_range())?;
    let m = total.rem_euclid(12) as i64 + 1;
    if !(-9999..=9999).contains(&y) {
        return Err(date_range());
    }
    let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let last = days_from_civil(next.0, next.1, 1) - days_from_civil(y, m, 1);
    date_of(y, m, i64::from(d.day()).min(last))
}

fn add_days(d: Date, days: i64) -> Eval<Date> {
    let (y, m, d) = civil_from_days(
        epoch_day(d)
            .checked_add(days)
            .filter(|x| x.unsigned_abs() < 10_000_000)
            .ok_or_else(date_range)?,
    );
    date_of(y, m, d)
}

fn time_of(nanos: i64) -> Time {
    let s = nanos / BILLION;
    Time::new(
        (s / 3600) as i8,
        (s / 60 % 60) as i8,
        (s % 60) as i8,
        (nanos % BILLION) as i32,
    )
    .unwrap()
}

/// `t` moved by whole days of seconds and nanoseconds on its clock.
fn add_clock(t: DateTime, seconds: i64, nanos: i64) -> Eval<DateTime> {
    let total = i128::from(day_nanos(t.time()))
        + i128::from(seconds) * i128::from(BILLION)
        + i128::from(nanos);
    let day = i128::from(DAY) * i128::from(BILLION);
    let days = i64::try_from(total.div_euclid(day)).map_err(|_| date_range())?;
    Ok(DateTime::from_parts(
        add_days(t.date(), days)?,
        time_of(total.rem_euclid(day) as i64),
    ))
}

/// The local date-time `dt` in zone `tz`, `ZonedDateTime.ofLocal`.
fn of_local(dt: DateTime, tz: &TimeZone, had: Offset) -> Eval<jiff::Zoned> {
    let (dt, offset) = match tz.to_ambiguous_timestamp(dt).offset() {
        AmbiguousOffset::Unambiguous { offset } => (dt, offset),
        AmbiguousOffset::Gap { before, after } => {
            let gap = i64::from(after.seconds() - before.seconds());
            (add_clock(dt, gap, 0)?, after)
        }
        AmbiguousOffset::Fold { before, after } => (dt, if had == after { after } else { before }),
    };
    let seconds =
        epoch_day(dt.date()) * DAY + day_nanos(dt.time()) / BILLION - i64::from(offset.seconds());
    let ts = jiff::Timestamp::new(seconds, 0)
        .and_then(|t| {
            t.checked_add(jiff::SignedDuration::from_nanos(i64::from(
                dt.time().subsec_nanosecond(),
            )))
        })
        .map_err(|_| date_range())?;
    Ok(ts.to_zoned(tz.clone()))
}

fn rezoned(z: &ZonedDateTime, new: jiff::Zoned) -> Value {
    Value::ZonedDateTime(Box::new(if z.zone_name().is_some() {
        ZonedDateTime::new(new)
    } else {
        ZonedDateTime::with_offset(new.timestamp(), new.offset())
    }))
}

fn instant(v: &Value) -> bool {
    matches!(
        v,
        Value::Date(_)
            | Value::LocalDateTime(_)
            | Value::LocalTime(_)
            | Value::ZonedTime(_)
            | Value::ZonedDateTime(_)
    )
}

/// A temporal instant plus a duration (TS-21, "Temporal value ±
/// duration"); `None` when `v` is no instant.
///
/// A subtraction negates each component alone: the duration of −86 399 s
/// and −999 999 999 ns that `d - PT23H59M59.999999999S` adds holds no whole
/// day (observed on Neo4j 2026.09.0).
fn plus(v: &Value, d: &IsoDuration, sign: i64) -> Option<Eval<Value>> {
    let (Some(months), Some(days)) = (d.months().checked_mul(sign), d.days().checked_mul(sign))
    else {
        return instant(v).then_some(Err(DURATION_RANGE));
    };
    let nanos = i64::from(d.nanos());
    // The nanoseconds count up from the seconds: with some, the negation of
    // the least number of seconds is in range (rmp #651).
    let (seconds, nanos) = match d.seconds().checked_mul(sign) {
        Some(s) => (s, nanos * sign),
        None if nanos > 0 => (i64::MAX, BILLION - nanos),
        None => return instant(v).then_some(Err(DURATION_RANGE)),
    };
    let dated = |x: Date| add_months(x, months).and_then(|x| add_days(x, days));
    Some(match v {
        Value::Date(x) => dated(*x)
            .and_then(|x| add_days(x, seconds / DAY))
            .map(Value::Date),
        Value::LocalDateTime(x) => dated(x.date())
            .and_then(|day| add_clock(DateTime::from_parts(day, x.time()), seconds, nanos))
            .map(Value::LocalDateTime),
        Value::LocalTime(x) => Ok(Value::LocalTime(add_time(*x, seconds, nanos))),
        Value::ZonedTime(x) => Ok(Value::ZonedTime(ZonedTime {
            time: add_time(x.time(), seconds, nanos),
            offset: x.offset_seconds(),
        })),
        Value::ZonedDateTime(z) => (|| {
            let mut now = z.zoned().clone();
            let tz = now.time_zone().clone();
            if months != 0 {
                let day = add_months(now.date(), months)?;
                now = of_local(DateTime::from_parts(day, now.time()), &tz, now.offset())?;
            }
            if days != 0 {
                let day = add_days(now.date(), days)?;
                now = of_local(DateTime::from_parts(day, now.time()), &tz, now.offset())?;
            }
            let ts = now.timestamp().as_nanosecond()
                + i128::from(seconds) * i128::from(BILLION)
                + i128::from(nanos);
            // `from_nanosecond` of jiff-core 0.1.1 does not check the range
            // that it documents.
            let nano = i128::from(BILLION);
            let ts = i64::try_from(ts.div_euclid(nano))
                .ok()
                .and_then(|s| jiff::Timestamp::new(s, ts.rem_euclid(nano) as i32).ok())
                .ok_or_else(date_range)?;
            Ok(rezoned(z, ts.to_zoned(tz)))
        })(),
        _ => return None,
    })
}

fn add_time(t: Time, seconds: i64, nanos: i64) -> Time {
    let day = i128::from(DAY) * i128::from(BILLION);
    let total =
        i128::from(day_nanos(t)) + i128::from(seconds) * i128::from(BILLION) + i128::from(nanos);
    time_of(total.rem_euclid(day) as i64)
}

/// `a op b`.
pub(crate) fn arithmetic(op: Op, a: &Value, b: &Value) -> Eval<Value> {
    if matches!(a, Value::Null) || matches!(b, Value::Null) {
        return Ok(Value::Null);
    }
    if let (Value::Int(x), Value::Int(y)) = (a, b) {
        return match op {
            Op::Add => x.checked_add(*y),
            Op::Sub => x.checked_sub(*y),
            Op::Mul => x.checked_mul(*y),
            Op::Div if *y == 0 => return Err(DIVISION),
            Op::Div => x.checked_div(*y),
        }
        .map(Value::Int)
        .ok_or(OVERFLOW);
    }
    if let Some(r) = exact(op, a, b) {
        return r;
    }
    if let (Some(x), Some(y)) = (as_float(a), as_float(b)) {
        // Neo4j fails for an integer 0, but not when both are literals.
        if op == Op::Div && y == 0.0 && matches!(b, Value::Int(_)) && neo4j() {
            return Err(Fault::Skip("a float divided by the integer 0"));
        }
        // IEEE 754 (GA01): only an exact division by zero fails.
        return Ok(Value::Float(match op {
            Op::Add => x + y,
            Op::Sub => x - y,
            Op::Mul => x * y,
            Op::Div => x / y,
        }));
    }
    match (op, a, b) {
        (Op::Add | Op::Sub, Value::Duration(x), Value::Duration(y)) => {
            let sign = if op == Op::Add { 1 } else { -1 };
            let (x, y) = (parts(x), parts(y));
            duration(
                x[0] + sign * y[0],
                x[1] + sign * y[1],
                x[2] + sign * y[2],
                x[3] + sign * y[3],
            )
        }
        (Op::Add, t, Value::Duration(d)) | (Op::Add, Value::Duration(d), t) => {
            plus(t, d, 1).unwrap_or(Err(TYPE))
        }
        (Op::Sub, t, Value::Duration(d)) => plus(t, d, -1).unwrap_or(Err(TYPE)),
        (Op::Mul, Value::Duration(d), Value::Int(k))
        | (Op::Mul, Value::Int(k), Value::Duration(d)) => {
            let k = i128::from(*k);
            let p = parts(d);
            duration(p[0] * k, p[1] * k, p[2] * k, p[3] * k)
        }
        // A factor or divisor beyond INT64, or a decimal, counts as the
        // FLOAT64 nearest to it.
        (Op::Mul | Op::Div, Value::Duration(_), k) if is_wide(k) => {
            arithmetic(op, a, &nearest_float(k))
        }
        (Op::Mul, k, Value::Duration(_)) if is_wide(k) => arithmetic(op, &nearest_float(k), b),
        (Op::Mul, Value::Duration(d), Value::Float(k))
        | (Op::Mul, Value::Float(k), Value::Duration(d)) => {
            from_fractions(parts(d).map(|p| p as f64 * k))
        }
        (Op::Div, Value::Duration(d), k) => match as_float(k) {
            Some(0.0) if neo4j() => Err(Fault::Skip("a duration divided by 0.0")),
            Some(0.0) => Err(DIVISION),
            Some(k) => from_fractions(parts(d).map(|p| p as f64 / k)),
            None => Err(TYPE),
        },
        _ => Err(TYPE),
    }
}

pub(crate) fn negate(v: &Value) -> Eval<Value> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Int(i) => i.checked_neg().map(Value::Int).ok_or(OVERFLOW),
        v if is_integer(v) => integer(-ratio(v).ok_or(TYPE)?.0).ok_or(OVERFLOW),
        Value::Numeric(n) => match &n.0 {
            Num::Decimal(d) => {
                decimal(&-BigInt::from(d.unscaled()), d.scale().into()).ok_or(OVERFLOW)
            }
            _ => Err(Fault::Skip("a wide float")),
        },
        // Neo4j computes `0 - f`, which has no negative zero.
        Value::Float(f) if neo4j() => Ok(Value::Float(0.0 - f)),
        Value::Float(f) => Ok(Value::Float(-f)),
        Value::Duration(d) => {
            let p = parts(d);
            duration(-p[0], -p[1], -p[2], -p[3])
        }
        _ => Err(TYPE),
    }
}

/// The most bytes or elements of a concatenation: a statement may double a
/// value once for each row.
const LONGEST: usize = 1 << 20;

pub(crate) fn concat(a: &Value, b: &Value) -> Eval<Value> {
    let long = |v: &Value| match v {
        Value::String(s) => s.len() > LONGEST,
        Value::List(l) => l.len() > LONGEST,
        _ => false,
    };
    if long(a) || long(b) {
        return Err(Fault::Skip("too large"));
    }
    Ok(match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Value::Null,
        (Value::String(x), Value::String(y)) => Value::string(&format!("{x}{y}")),
        (Value::List(x), Value::List(y)) => list(x.iter().chain(y.iter()).cloned().collect()),
        (Value::Path(x), Value::Path(y)) => {
            if x.last() != y.first() {
                return Err(Fault::Code("22G0Z"));
            }
            Value::Path(x.iter().chain(&y[1..]).copied().collect::<Vec<_>>().into())
        }
        _ => return Err(TYPE),
    })
}

pub(crate) fn list(v: Vec<Value>) -> Value {
    Value::List(v.into())
}

/// The canonical composition of two characters, for the letters of the
/// generator's alphabet and their case mappings (UnicodeData.txt 17.0,
/// field 5).
const COMPOSED: [(char, char, char); 15] = [
    ('A', '\u{301}', 'Á'),
    ('E', '\u{301}', 'É'),
    ('I', '\u{301}', 'Í'),
    ('S', '\u{301}', 'Ś'),
    ('Z', '\u{301}', 'Ź'),
    ('a', '\u{301}', 'á'),
    ('e', '\u{301}', 'é'),
    ('i', '\u{301}', 'í'),
    ('s', '\u{301}', 'ś'),
    ('z', '\u{301}', 'ź'),
    ('A', '\u{30A}', 'Å'),
    ('a', '\u{30A}', 'å'),
    ('Å', '\u{301}', 'Ǻ'),
    ('å', '\u{301}', 'ǻ'),
    ('k', '\u{301}', 'ḱ'),
];

fn decompose(c: char, out: &mut String) {
    // U+212B ANGSTROM SIGN is a singleton: it never comes back.
    let c = if c == '\u{212B}' { 'Å' } else { c };
    match COMPOSED.iter().find(|(_, _, x)| *x == c) {
        Some((base, mark, _)) => {
            decompose(*base, out);
            out.push(*mark);
        }
        None => out.push(c),
    }
}

/// The normal form `f` of a string over the generator's alphabet. Both
/// combining marks have class 230, so none is reordered and only the first
/// after a base composes with it, or the second when the first did.
pub(crate) fn normal(s: &str, f: Form) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            'ﬁ' if matches!(f, Form::Nfkc | Form::Nfkd) => out.push_str("fi"),
            c => decompose(c, &mut out),
        }
    }
    if matches!(f, Form::Nfd | Form::Nfkd) {
        return out;
    }
    let mut composed: Vec<char> = Vec::new();
    let mut blocked = true;
    for c in out.chars() {
        let mark = matches!(c, '\u{301}' | '\u{30A}');
        if mark
            && !blocked
            && let Some(last) = composed.last_mut()
            && let Some((_, _, x)) = COMPOSED.iter().find(|(b, m, _)| b == last && *m == c)
        {
            *last = *x;
            continue;
        }
        composed.push(c);
        blocked = mark;
    }
    composed.into_iter().collect()
}

/// The local clock of an instant that has a date.
fn civil(v: &Value) -> Option<DateTime> {
    Some(match v {
        Value::Date(d) => DateTime::from_parts(*d, Time::midnight()),
        Value::LocalDateTime(d) => *d,
        _ => return None,
    })
}

fn civil_nanos(d: DateTime) -> i128 {
    i128::from(epoch_day(d.date())) * i128::from(DAY) * i128::from(BILLION)
        + i128::from(day_nanos(d.time()))
}

/// The whole months from `a` to `b` by the calendar and the clock.
fn whole_months(a: DateTime, b: DateTime) -> i64 {
    let (from, mut to) = (epoch_day(a.date()), epoch_day(b.date()));
    let (start, end) = (day_nanos(a.time()), day_nanos(b.time()));
    // A last day that is not whole does not count, before the months do:
    // from 31 December 23:59 to 1 March 12:00 is to 28 or 29 February, one
    // month and some days (java.time, `LocalDateTime.until`; observed on
    // Neo4j 2026.09.0).
    if to > from && end < start {
        to -= 1;
    } else if to < from && end > start {
        to += 1;
    }
    let (y, m, day) = civil_from_days(to);
    let first = i64::from(a.day());
    let months = (y - i64::from(a.year())) * 12 + m - i64::from(a.month());
    if months > 0 && day < first {
        months - 1
    } else if months < 0 && day > first {
        months + 1
    } else {
        months
    }
}

/// The whole months, whole days and the rest from `a` to `b` on one clock.
fn between(a: DateTime, b: DateTime) -> Eval<Value> {
    let months = whole_months(a, b);
    let at = DateTime::from_parts(add_months(a.date(), months)?, a.time());
    let left = civil_nanos(b) - civil_nanos(at);
    let day = i128::from(DAY) * i128::from(BILLION);
    duration(months.into(), left / day, 0, left % day)
}

fn text(v: &Value) -> Eval<Option<&str>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => Err(TYPE),
    }
}

/// A call of a function that needs no graph.
#[allow(clippy::too_many_lines)]
pub(crate) fn call(f: Fun, xs: &[Value]) -> Eval<Value> {
    if xs.iter().any(|x| matches!(x, Value::Null)) {
        return Ok(Value::Null);
    }
    let count = |n: usize| Value::Int(n as i64);
    let string = |s: String| Value::string(&s);
    Ok(match f {
        Fun::CharLength => count(text(&xs[0])?.unwrap().chars().count()),
        Fun::Upper => string(text(&xs[0])?.unwrap().to_uppercase()),
        Fun::Lower => string(text(&xs[0])?.unwrap().to_lowercase()),
        Fun::Trim => string(text(&xs[0])?.unwrap().trim_matches(' ').to_owned()),
        Fun::Normalize(form) => string(normal(text(&xs[0])?.unwrap(), form)),
        Fun::Left | Fun::Right => {
            let s: Vec<char> = text(&xs[0])?.unwrap().chars().collect();
            let Value::Int(n) = xs[1] else {
                return Err(TYPE);
            };
            // Neo4j's length is a Java `int`.
            let Some(n) = (usize::try_from(n).ok()).filter(|n| !neo4j() || *n <= i32::MAX as usize)
            else {
                return Err(Fault::Code("22011"));
            };
            let n = n.min(s.len());
            string(if f == Fun::Left {
                s[..n].iter().collect()
            } else {
                s[s.len() - n..].iter().collect()
            })
        }
        Fun::Size | Fun::Cardinality => match &xs[0] {
            Value::List(l) => count(l.len()),
            _ => return Err(TYPE),
        },
        Fun::TrimList => match (&xs[0], &xs[1]) {
            (Value::List(l), Value::Int(n)) => {
                let n = usize::try_from(*n).ok().filter(|n| *n <= l.len());
                let n = n.ok_or(Fault::Code("22G0C"))?;
                list(l[..l.len() - n].to_vec())
            }
            _ => return Err(TYPE),
        },
        Fun::PathCardinality => match &xs[0] {
            Value::Path(p) => count(p.len()),
            _ => return Err(TYPE),
        },
        Fun::Fields => match &xs[0] {
            Value::Record(r) => count(r.len()),
            _ => return Err(TYPE),
        },
        Fun::PathLength => match &xs[0] {
            Value::Path(p) => count(p.len() / 2),
            _ => return Err(TYPE),
        },
        Fun::Elements => match &xs[0] {
            Value::Path(p) => list(
                p.iter()
                    .enumerate()
                    .map(|(i, id)| {
                        if i % 2 == 0 {
                            Value::Node(*id)
                        } else {
                            Value::Edge(*id)
                        }
                    })
                    .collect(),
            ),
            _ => return Err(TYPE),
        },
        Fun::Xor => match (&xs[0], &xs[1]) {
            (Value::Bool(a), Value::Bool(b)) => Value::Bool(a != b),
            _ => return Err(TYPE),
        },
        Fun::Math(m) => return math(m, xs),
        Fun::TrimOne(side) => match xs {
            [Value::Bytes(c), Value::Bytes(s)] => match **c {
                [c] => Value::Bytes(trimmed(s, side, |x| *x == c).to_vec().into()),
                _ => return Err(Fault::Code("22027")),
            },
            [Value::Bytes(s)] => Value::Bytes(trimmed(s, side, |x| *x == 0).to_vec().into()),
            _ => {
                let c: Vec<char> = match xs {
                    [_] => vec![' '],
                    _ => text(&xs[0])?.unwrap().chars().collect(),
                };
                let s: Vec<char> = text(&xs[xs.len() - 1])?.unwrap().chars().collect();
                if c.len() != 1 {
                    return Err(Fault::Code("22027"));
                }
                string(trimmed(&s, side, |x| *x == c[0]).iter().collect())
            }
        },
        Fun::TrimSet(side) => {
            let s: Vec<char> = text(&xs[0])?.unwrap().chars().collect();
            let set = xs.get(1).map_or(Ok(Some(" ")), text)?.unwrap();
            string(trimmed(&s, side, |x| set.contains(*x)).iter().collect())
        }
        Fun::Directed(_)
        | Fun::SourceOf(_)
        | Fun::DestinationOf(_)
        | Fun::AllDifferent
        | Fun::Same
        | Fun::SameId => return Err(Fault::Skip("a predicate of elements without a graph")),
        Fun::AbsDuration => match &xs[0] {
            Value::Duration(d) if duration_key(d).0 < 0 => return negate(&xs[0]),
            Value::Duration(_) => xs[0].clone(),
            _ => return Err(TYPE),
        },
        Fun::Between | Fun::BetweenMonths | Fun::BetweenSeconds => {
            return span(f, &xs[0], &xs[1]);
        }
    })
}

/// `s` without the elements at its ends that `takes` accepts.
fn trimmed<T>(mut s: &[T], side: Side, takes: impl Fn(&T) -> bool) -> &[T] {
    while let Some((first, rest)) = s.split_first().filter(|_| side != Side::Trailing) {
        if !takes(first) {
            break;
        }
        s = rest;
    }
    while let Some((last, rest)) = s.split_last().filter(|_| side != Side::Leading) {
        if !takes(last) {
            break;
        }
        s = rest;
    }
    s
}

/// A numeric function of numbers. `ABS`, `MOD`, `FLOOR` and `CEIL` of an
/// integer are exact, as in ISO/IEC 9075-2 6.30; the others are of FLOAT64
/// (ID069). `SQRT(x)` is `POWER(x, 0.5)` there. Infinity and NaN are results
/// (GA01), but not of an argument that a function excludes.
fn math(m: Math, xs: &[Value]) -> Eval<Value> {
    match (m, &xs[0], xs.get(1)) {
        (Math::Abs, Value::Int(x), _) => return x.checked_abs().map(Value::Int).ok_or(OVERFLOW),
        (Math::Floor | Math::Ceil, x @ Value::Int(_), _) => return Ok(x.clone()),
        (Math::Mod, Value::Int(_), Some(Value::Int(0))) => return Err(DIVISION),
        (Math::Mod, Value::Int(x), Some(Value::Int(y))) => {
            return Ok(Value::Int(x.checked_rem(*y).unwrap_or(0)));
        }
        _ => {}
    }
    let x = as_float(&xs[0]).ok_or(TYPE)?;
    let y = xs.get(1).map_or(Some(0.0), as_float).ok_or(TYPE)?;
    let logarithm = |x: f64| match x <= 0.0 {
        true => Err(Fault::Code("2201E")),
        false => Ok(x.ln()),
    };
    let power = |x: f64, y: f64| {
        if x == 0.0 && y < 0.0 || x < 0.0 && y.is_finite() && y.fract() != 0.0 {
            return Err(Fault::Code("2201F"));
        }
        Ok(x.powf(y))
    };
    Ok(Value::Float(match m {
        Math::Abs => x.abs(),
        Math::Mod => x % y,
        Math::Floor => x.floor(),
        Math::Ceil => x.ceil(),
        Math::Sqrt if x < 0.0 => return Err(Fault::Code("2201F")),
        Math::Sqrt => x.sqrt(),
        Math::Power => power(x, y)?,
        Math::Exp => x.exp(),
        Math::Ln => logarithm(x)?,
        Math::Log10 => {
            logarithm(x)?;
            x.log10()
        }
        // The base first.
        Math::Log => {
            let (base, ln) = (logarithm(x)?, logarithm(y)?);
            // Exact to the last digit where there is a function for it.
            match x {
                2.0 => y.log2(),
                10.0 => y.log10(),
                _ => ln / base,
            }
        }
        Math::Sin => x.sin(),
        Math::Cos => x.cos(),
        Math::Tan => x.tan(),
        Math::Cot => x.cos() / x.sin(),
        Math::Sinh => x.sinh(),
        Math::Cosh => x.cosh(),
        Math::Tanh => x.tanh(),
        Math::Asin => x.asin(),
        Math::Acos => x.acos(),
        Math::Atan => x.atan(),
        Math::Degrees => x.to_degrees(),
        Math::Radians => x.to_radians(),
    }))
}

/// The duration from `a` to `b` of the function `f` (TS-21).
fn span(f: Fun, a: &Value, b: &Value) -> Eval<Value> {
    let only_months = f == Fun::BetweenMonths;
    let clocks = match (a, b) {
        (Value::LocalTime(a), Value::LocalTime(b)) => Some(day_nanos(*b) - day_nanos(*a)),
        (Value::ZonedTime(a), Value::ZonedTime(b)) => {
            Some(zoned_time_key(b).0 - zoned_time_key(a).0)
        }
        _ => None,
    };
    if let Some(n) = clocks {
        // Two times have no months between them.
        return if only_months {
            Err(Fault::Code("22G14"))
        } else {
            duration(0, 0, 0, n.into())
        };
    }
    if let (Value::ZonedDateTime(a), Value::ZonedDateTime(b)) = (a, b) {
        let tz = a.zoned().time_zone().clone();
        let b = b.zoned().timestamp().to_zoned(tz.clone());
        // The months and the days are those of the clocks; the rest is the
        // time that passes, which counts a change of the offset (TS-21;
        // observed on Neo4j 2026.09.0).
        let mut at = a.zoned().clone();
        let (mut months, mut days) = (0, 0);
        if f != Fun::BetweenSeconds {
            months = whole_months(at.datetime(), b.datetime());
        }
        if only_months {
            return duration(months.into(), 0, 0, 0);
        }
        if months != 0 {
            let day = add_months(at.date(), months)?;
            at = of_local(DateTime::from_parts(day, at.time()), &tz, at.offset())?;
        }
        if f == Fun::Between {
            let day = i128::from(DAY) * i128::from(BILLION);
            days = (civil_nanos(b.datetime()) - civil_nanos(at.datetime())) / day;
        }
        if days != 0 {
            let date = add_days(at.date(), days as i64)?;
            at = of_local(DateTime::from_parts(date, at.time()), &tz, at.offset())?;
        }
        let left = b.timestamp().as_nanosecond() - at.timestamp().as_nanosecond();
        return duration(months.into(), days, 0, left);
    }
    match (civil(a), civil(b)) {
        (Some(a), Some(b)) => match f {
            Fun::BetweenMonths => duration(whole_months(a, b).into(), 0, 0, 0),
            Fun::BetweenSeconds => duration(0, 0, 0, civil_nanos(b) - civil_nanos(a)),
            _ => between(a, b),
        },
        _ => Err(Fault::Code("22G14")),
    }
}

/// A component of a temporal value, by its lower-camel-case name.
pub(crate) fn component(v: &Value, name: &str) -> Eval<Value> {
    let (date, time, offset) = match v {
        Value::Null => return Ok(Value::Null),
        Value::Date(d) => (Some(*d), None, None),
        Value::LocalTime(t) => (None, Some(*t), None),
        Value::LocalDateTime(t) => (Some(t.date()), Some(t.time()), None),
        Value::ZonedTime(t) => (None, Some(t.time()), Some(t.offset_seconds())),
        Value::ZonedDateTime(z) => {
            if name == "epochSeconds" {
                return Ok(Value::Int(
                    z.zoned()
                        .timestamp()
                        .as_nanosecond()
                        .div_euclid(i128::from(BILLION)) as i64,
                ));
            }
            (
                Some(z.zoned().date()),
                Some(z.zoned().time()),
                Some(z.zoned().offset().seconds()),
            )
        }
        Value::Duration(d) => {
            let of = |x: i64, n: i64| x % n;
            // The seconds of a negative duration are those below it, and
            // the nanoseconds are never negative, as in Neo4j 2026.09.0
            // (observed; `DurationFields.java`).
            let seconds = d.seconds();
            return Ok(Value::Int(match name {
                "years" => d.months() / 12,
                "quarters" => d.months() / 3,
                "months" => d.months(),
                "weeks" => d.days() / 7,
                "days" => d.days(),
                "hours" => seconds / 3600,
                "minutes" => seconds / 60,
                "seconds" => seconds,
                "monthsOfYear" => of(d.months(), 12),
                "daysOfWeek" => of(d.days(), 7),
                "minutesOfHour" => of(seconds / 60, 60),
                "secondsOfMinute" => of(seconds, 60),
                "nanosecondsOfSecond" => d.nanos().into(),
                _ => return Err(Fault::Code("22G07")),
            }));
        }
        _ => return Err(TYPE),
    };
    let missing = Fault::Code("22G05");
    let day = |f: fn(Date) -> i64| date.map(|d| Value::Int(f(d))).ok_or(missing.clone());
    let clock = |f: fn(Time) -> i64| time.map(|t| Value::Int(f(t))).ok_or(missing.clone());
    match name {
        "year" => day(|d| d.year().into()),
        "quarter" => day(|d| (i64::from(d.month()) + 2) / 3),
        "month" => day(|d| d.month().into()),
        "day" => day(|d| d.day().into()),
        "ordinalDay" => day(|d| epoch_day(d) - days_from_civil(d.year().into(), 1, 1) + 1),
        "dayOfWeek" => day(|d| (epoch_day(d) + 3).rem_euclid(7) + 1),
        "hour" => clock(|t| t.hour().into()),
        "minute" => clock(|t| t.minute().into()),
        "second" => clock(|t| t.second().into()),
        "millisecond" => clock(|t| i64::from(t.subsec_nanosecond()) / 1_000_000),
        "nanosecond" => clock(|t| t.subsec_nanosecond().into()),
        "offsetSeconds" => offset.map(|o| Value::Int(o.into())).ok_or(missing),
        _ => Err(missing),
    }
}

/// The exact sum of floats: Shewchuk's expansions, "Adaptive Precision
/// Floating-Point Arithmetic" (1997), GROW-EXPANSION.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExactSum(Vec<f64>);

impl ExactSum {
    pub(crate) fn add(&mut self, x: f64) {
        let mut q = x;
        let mut out = Vec::with_capacity(self.0.len() + 1);
        for &e in &self.0 {
            let s = q + e;
            let bb = s - q;
            let err = (q - (s - bb)) + (e - bb);
            if err != 0.0 {
                out.push(err);
            }
            q = s;
        }
        out.push(q);
        self.0 = out;
    }

    /// The sum, to within one rounding.
    pub(crate) fn value(&self) -> f64 {
        self.0.iter().sum()
    }
}

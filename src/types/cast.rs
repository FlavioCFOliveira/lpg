//! Conversion of a value to a declared type: `CAST` (GA05) and the
//! assignment to a site of a declared type (rmp #567; TS-21).
//!
//! * [`cast`] is what a text writes. A value that belongs to the target is
//!   returned as it is, NULL goes to every nullable type, and each other
//!   pair of a value and a type has one answer in the table below.
//! * [`assign`] is what a site with a declared type does with a value: a
//!   typed variable, a parameter, a column. Only a string changes, to the
//!   declared length; every other value must belong to the type.
//! * [`fit`] is the part of [`assign`] that adjusts lengths, for a property,
//!   whose type the graph type checks afterwards.
//!
//! | From | To | Result |
//! |---|---|---|
//! | string | boolean, number | the literal it spells, spaces around it aside; 22018 |
//! | string | date, time, datetime | the lexical form of the type; 22007 |
//! | string | duration | its lexical form, of the kind asked; 22G0H |
//! | boolean, number, date, time, datetime, duration | string | its lexical form |
//! | number | number | truncated towards zero for an integer, rounded to the nearest for a float; 22003 |
//! | datetime | date, time, the other datetime | the part it shows; a local value is in the session's zone |
//! | date | datetime | midnight |
//! | local time | zoned time, and back | with the offset of the session's zone; without its offset |
//! | string, byte string | the same with a length | cut when only padding is lost, with the warning 01004, else 22001; padded to the minimum |
//! | list | list | each element; 22G0B, 22G0C |
//! | record | record | each declared field; 22G0X, 22G0Y |
//! | node, edge | a reference type | itself, if it belongs; 22G0V, 22G0W |
//! | any | a union | the first member in precedence order that takes it |
//!
//! Every other pair fails with 22G03. No message holds the value, which can
//! come from a parameter (FR-OBS-002).
//!
//! **Numbers.** [`integer`], [`float`] and [`Number::of`] are the only
//! places that know which numbers [`Value`] can hold.
//!
//! Ported from zu @ `a821319` (<https://github.com/tamnd/zu>, Apache-2.0,
//! see `LICENSE-APACHE`), `crates/zu-query/src/cast.rs` (`cast_noting`, its
//! cells and their conditions). Adapted: lpg's values, zones and lexical
//! forms; the values that already belong to the target; closed reference
//! types; memory charges; errors without the value. The length rules follow
//! selene-db @ `19b39d1` (<https://github.com/jscott3201/selene-db>,
//! Copyright 2026 Justin Scott, MIT OR Apache-2.0)
//! `crates/selene-core/src/character_string_type.rs`
//! (`coerce_character_string_to_type`).

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

use super::value_type::{Elements, Fields, IntType, Length, TypeKind, ValueType, field};
use super::{IsoDuration, Value, ZonedDateTime, ZonedTime, float_cmp, lexical, temporal};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::expr::type_name;
use crate::sync::Arc;

/// What a conversion needs besides the value and the type.
pub(crate) trait Site: Elements {
    /// Charges `bytes` that the conversion is about to allocate.
    ///
    /// # Errors
    ///
    /// Those of the statement's memory.
    fn charge(&mut self, bytes: u64) -> Result<(), Error>;
    /// Notes that a cast cut padding from a string: the statement completes
    /// with 01004.
    fn truncated(&mut self);
    /// The statement's instant.
    fn now(&self) -> Timestamp;
    /// The session's time zone.
    ///
    /// # Errors
    ///
    /// Where no session runs the conversion, which is then not done there.
    fn zone(&self) -> Result<TimeZone, Error>;
}

/// The bytes of a value in a list or a record.
const SLOT: u64 = size_of::<Value>() as u64;

/// 22G03 for a pair of types without a conversion.
fn forbidden(v: &Value, t: &ValueType) -> Error {
    Error::new(
        codes::C22G03,
        format!(
            "invalid value type: {} is not a value of type {t}",
            type_name(v)
        ),
    )
}

fn null_refused(t: &ValueType) -> Error {
    Error::new(
        codes::C22004,
        format!("null value not allowed: NULL is not a value of type {t}"),
    )
}

fn out_of_range(t: &ValueType) -> Error {
    Error::new(
        codes::C22003,
        format!("numeric value out of range: the number is not a value of type {t}"),
    )
}

fn not_castable(t: &ValueType) -> Error {
    Error::new(
        codes::C22018,
        format!("invalid character value for cast: the string is not a value of type {t}"),
    )
}

/// Whether `e` says that the value does not go into the type, and not that
/// the statement cannot go on.
fn is_data_exception(e: &Error) -> bool {
    e.code().starts_with("22")
}

/// `CAST(v AS t)`.
///
/// # Errors
///
/// The conditions of the module documentation; 22004 for NULL to a type
/// that is `NOT NULL`; the errors of `site`.
pub(crate) fn cast(v: Value, t: &ValueType, site: &mut dyn Site) -> Result<Value, Error> {
    use TypeKind as K;
    if matches!(v, Value::Null) {
        return if t.is_nullable() {
            Ok(v)
        } else {
            Err(null_refused(t))
        };
    }
    if t.contains(&v, site)? {
        return Ok(v);
    }
    match t.kind() {
        K::Bool => match &v {
            Value::String(s) => {
                let s = s.trim_matches(' ');
                if s.eq_ignore_ascii_case("true") {
                    Ok(Value::Bool(true))
                } else if s.eq_ignore_ascii_case("false") {
                    Ok(Value::Bool(false))
                } else {
                    Err(not_castable(t))
                }
            }
            _ => Err(forbidden(&v, t)),
        },
        K::Int(_) | K::Decimal(_) | K::Float(_) => to_number(&v, t),
        K::String(l) => {
            let text = match &v {
                Value::String(s) => s.clone(),
                Value::Bool(_)
                | Value::Int(_)
                | Value::Float(_)
                | Value::Date(_)
                | Value::LocalTime(_)
                | Value::LocalDateTime(_)
                | Value::ZonedTime(_)
                | Value::ZonedDateTime(_)
                | Value::Duration(_) => Arc::from(lexical::lexical(&v)),
                _ => return Err(forbidden(&v, t)),
            };
            let (text, cut) = fit_text(text, *l, true, t, site)?;
            if cut {
                site.truncated();
            }
            Ok(Value::String(text))
        }
        K::Bytes(l) => match v {
            Value::Bytes(b) => {
                let (b, cut) = fit_bytes(b, *l, true, t, site)?;
                if cut {
                    site.truncated();
                }
                Ok(Value::Bytes(b))
            }
            v => Err(forbidden(&v, t)),
        },
        K::Date
        | K::LocalTime
        | K::ZonedTime
        | K::LocalDateTime
        | K::ZonedDateTime
        | K::YearToMonth
        | K::DayToSecond
        | K::Duration => to_temporal(&v, t, site),
        K::List(element, max) => {
            match v {
                Value::List(items) => {
                    if items.len() as u64 > *max {
                        return Err(Error::new(
                            codes::C22G0B,
                            format!(
                                "list data, right truncation: a list of {} elements is not a value \
                             of type {t}",
                                items.len()
                            ),
                        ));
                    }
                    site.charge(2 * (16 + SLOT * items.len() as u64))?;
                    let mut out = Vec::with_capacity(items.len());
                    for (i, x) in items.iter().enumerate() {
                        out.push(cast(x.clone(), element, site).map_err(|e| {
                        wrap(e, codes::C22G0C, || {
                            format!("list element error: element {i} is not a value of type {element}")
                        })
                    })?);
                    }
                    Ok(Value::List(out.into()))
                }
                v => Err(forbidden(&v, t)),
            }
        }
        K::Record(Some(fs)) => match v {
            Value::Record(values) => to_record(&values, fs, site),
            v => Err(forbidden(&v, t)),
        },
        K::Node(_) | K::Edge(_) | K::Graph(_) | K::Table(_) => {
            let base = match v {
                Value::Node(_) => matches!(t.kind(), K::Node(_)),
                Value::Edge(_) => matches!(t.kind(), K::Edge(_)),
                Value::Graph(_) => matches!(t.kind(), K::Graph(_)),
                Value::Table(_) => matches!(t.kind(), K::Table(_)),
                _ => return Err(forbidden(&v, t)),
            };
            Err(if base {
                Error::new(
                    codes::C22G0W,
                    format!(
                        "reference value, invalid constrained type: the value is not of type {t}"
                    ),
                )
            } else {
                Error::new(
                    codes::C22G0V,
                    format!(
                        "reference value, invalid base type: {} is not of type {t}",
                        type_name(&v)
                    ),
                )
            })
        }
        K::Union(ts) => {
            for m in ts {
                match cast(v.clone(), m, site) {
                    Err(e) if is_data_exception(&e) => {}
                    done => return done,
                }
            }
            Err(forbidden(&v, t))
        }
        // The values of these belong to them already.
        K::Nothing | K::Null | K::Point | K::Record(None) | K::Path | K::Property | K::Any => {
            Err(forbidden(&v, t))
        }
    }
}

/// The value that a site of declared type `t` holds when `v` is assigned to
/// it: `v`, with the length of a string adjusted.
///
/// # Errors
///
/// 22004 for NULL to a `NOT NULL` site; 22001 for a string that is too
/// long; 22G03 for a value of another type; the errors of `site`.
pub(crate) fn assign(v: Value, t: &ValueType, site: &mut dyn Site) -> Result<Value, Error> {
    if t.contains(&v, site)? {
        return Ok(v);
    }
    if matches!(v, Value::Null) {
        return Err(null_refused(t));
    }
    let v = fit(v, t, site)?;
    if t.contains(&v, site)? {
        Ok(v)
    } else {
        Err(forbidden(&v, t))
    }
}

/// Whether [`fit`] can change a value for a site of type `t`.
pub(crate) fn adjusts(t: &ValueType) -> bool {
    match t.kind() {
        TypeKind::String(l) | TypeKind::Bytes(l) => *l != Length::ANY,
        TypeKind::List(t, _) => adjusts(t),
        TypeKind::Record(Some(fs)) => fs.iter().any(|(_, t)| adjusts(t)),
        TypeKind::Union(ts) => ts.iter().any(adjusts),
        _ => false,
    }
}

/// `v` with the strings in it cut or padded to the lengths `t` declares; a
/// value of another type is returned as it is.
///
/// # Errors
///
/// 22001 for a string that loses more than padding; 22G03 for one shorter
/// than a minimum, which only a fixed length pads; the errors of `site`.
pub(crate) fn fit(v: Value, t: &ValueType, site: &mut dyn Site) -> Result<Value, Error> {
    if !adjusts(t) {
        return Ok(v);
    }
    Ok(match (t.kind(), v) {
        (TypeKind::String(l), Value::String(s)) => {
            Value::String(fit_text(s, *l, l.fixed, t, site)?.0)
        }
        (TypeKind::Bytes(l), Value::Bytes(b)) => {
            Value::Bytes(fit_bytes(b, *l, l.fixed, t, site)?.0)
        }
        (TypeKind::List(element, _), Value::List(items)) => {
            site.charge(2 * (16 + SLOT * items.len() as u64))?;
            let mut out = Vec::with_capacity(items.len());
            for x in items.iter() {
                out.push(fit(x.clone(), element, site)?);
            }
            Value::List(out.into())
        }
        (TypeKind::Record(Some(fs)), Value::Record(values)) => {
            site.charge(2 * (16 + (SLOT + 16) * values.len() as u64))?;
            let mut out = Vec::with_capacity(values.len());
            for (n, x) in values.iter() {
                let x = x.clone();
                let x = match field(fs, n) {
                    Some(t) => fit(x, t, site)?,
                    None => x,
                };
                out.push((n.clone(), x));
            }
            Value::Record(out.into())
        }
        (TypeKind::Union(ts), v) => {
            if t.contains(&v, site)? {
                return Ok(v);
            }
            let mut refused = None;
            for m in ts {
                match fit(v.clone(), m, site) {
                    Ok(x) if m.contains(&x, site)? => return Ok(x),
                    Ok(_) => {}
                    Err(e) if is_data_exception(&e) => refused = Some(e),
                    Err(e) => return Err(e),
                }
            }
            match refused {
                Some(e) => return Err(e),
                None => v,
            }
        }
        (_, v) => v,
    })
}

/// `e` as the cause of the condition `status`, if it is one of the value.
fn wrap(e: Error, status: crate::gqlstatus::GqlStatus, what: impl FnOnce() -> String) -> Error {
    if is_data_exception(&e) {
        Error::new(status, what()).caused_by(e)
    } else {
        e
    }
}

/// The 22001 error of a string longer than `t` holds.
fn too_long(t: &ValueType) -> Error {
    Error::new(
        codes::C22001,
        format!("string data, right truncation: the string is longer than {t} holds"),
    )
}

/// The 22G03 error of a string shorter than `t` asks.
fn too_short(t: &ValueType) -> Error {
    Error::new(
        codes::C22G03,
        format!("invalid value type: the string is shorter than {t} asks"),
    )
}

/// `s` with a length that `l` accepts, and whether spaces were cut from it:
/// padded with spaces if `pad` holds.
fn fit_text(
    s: Arc<str>,
    l: Length,
    pad: bool,
    t: &ValueType,
    site: &mut dyn Site,
) -> Result<(Arc<str>, bool), Error> {
    let n = s.chars().count() as u64;
    if l.accepts(n) {
        return Ok((s, false));
    }
    if n > l.max {
        // `max` is below the number of characters.
        let at = s
            .char_indices()
            .nth(l.max as usize)
            .map_or(s.len(), |(at, _)| at);
        if s[at..].bytes().any(|b| b != b' ') {
            return Err(too_long(t));
        }
        site.charge(16 + at as u64)?;
        return Ok((Arc::from(&s[..at]), true));
    }
    let missing = l.min - n;
    let bytes = s.len() as u64 + missing;
    if !pad {
        return Err(too_short(t));
    }
    if bytes > u64::from(u32::MAX) {
        return Err(too_long(t));
    }
    site.charge(2 * (16 + bytes))?;
    let mut out = String::with_capacity(bytes as usize);
    out.push_str(&s);
    out.extend(std::iter::repeat_n(' ', missing as usize));
    Ok((out.into(), false))
}

/// [`fit_text`] of a byte string, whose padding is X'00'.
fn fit_bytes(
    b: Arc<[u8]>,
    l: Length,
    pad: bool,
    t: &ValueType,
    site: &mut dyn Site,
) -> Result<(Arc<[u8]>, bool), Error> {
    let n = b.len() as u64;
    if l.accepts(n) {
        return Ok((b, false));
    }
    if n > l.max {
        let (kept, cut) = b.split_at(l.max as usize);
        if cut.iter().any(|b| *b != 0) {
            return Err(too_long(t));
        }
        site.charge(16 + l.max)?;
        return Ok((kept.into(), true));
    }
    if !pad {
        return Err(too_short(t));
    }
    site.charge(2 * (16 + l.min))?;
    let mut out = Vec::with_capacity(l.min as usize);
    out.extend_from_slice(&b);
    out.resize(l.min as usize, 0);
    Ok((out.into(), false))
}

/// The fields `values` as a record of type `RECORD {fs}`: the declared
/// fields alone.
fn to_record(
    values: &[(Arc<str>, Value)],
    fs: &Fields,
    site: &mut dyn Site,
) -> Result<Value, Error> {
    site.charge(2 * (16 + (SLOT + 16) * fs.len() as u64))?;
    let mut out = Vec::with_capacity(fs.len());
    for (n, t) in fs {
        let Some((name, x)) = values.iter().find(|(name, _)| **name == **n) else {
            return Err(Error::new(
                codes::C22G0Y,
                format!("record field missing: the record has no field '{n}'"),
            ));
        };
        let x = cast(x.clone(), t, site).map_err(|e| {
            wrap(e, codes::C22G0X, || {
                format!(
                    "record data, field unassignable: the field '{n}' is not a value of type {t}"
                )
            })
        })?;
        out.push((name.clone(), x));
    }
    Ok(Value::Record(out.into()))
}

// Numbers.

/// A number on its way from one type to another.
enum Number {
    /// An integer.
    Int(i128),
    /// A binary floating point number.
    Float(f64),
}

impl Number {
    /// The number `v` holds or spells: an integer or decimal text without an
    /// exponent keeps every digit before its point. `None` for a value of
    /// another type.
    fn of(v: &Value, t: &ValueType) -> Result<Option<Number>, Error> {
        Ok(Some(match v {
            Value::Int(i) => Number::Int(i128::from(*i)),
            Value::Float(f) => Number::Float(*f),
            Value::String(s) => Number::parse(s.trim_matches(' '), t)?,
            _ => return Ok(None),
        }))
    }

    fn parse(s: &str, t: &ValueType) -> Result<Number, Error> {
        if let Some(f) = lexical::parse_float(s).filter(|f| !f.is_finite()) {
            return Ok(Number::Float(f));
        }
        let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
        let numeric = digits.contains(|c: char| c.is_ascii_digit())
            && digits
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
        // `f64::from_str` accepts no other text of these characters than a
        // number.
        let f = match s.parse::<f64>() {
            Ok(f) if numeric => f,
            _ => return Err(not_castable(t)),
        };
        if matches!(t.kind(), TypeKind::Int(_)) && !digits.contains(['e', 'E']) {
            // The digits before the point, whatever a float keeps of them.
            let whole = s.split('.').next().unwrap_or(s);
            return match whole {
                "" | "+" | "-" => Ok(Number::Int(0)),
                _ => whole.parse().map(Number::Int).map_err(|_| out_of_range(t)),
            };
        }
        if f.is_finite() {
            Ok(Number::Float(f))
        } else {
            Err(out_of_range(t))
        }
    }
}

/// `v` as a number of the numeric type `t`.
fn to_number(v: &Value, t: &ValueType) -> Result<Value, Error> {
    let Some(n) = Number::of(v, t)? else {
        return Err(forbidden(v, t));
    };
    let v = match (t.kind(), n) {
        (TypeKind::Int(i), Number::Int(n)) => integer(n, *i),
        // Truncated towards zero, as Neo4j's `toInteger`. The comparison is
        // false for NaN, and 2^127 is the first float past `i128`.
        (TypeKind::Int(i), Number::Float(f)) if f.abs() < 2f64.powi(127) => {
            integer(f.trunc() as i128, *i)
        }
        (TypeKind::Float(bits), Number::Int(n)) => float(n as f64, *bits),
        (TypeKind::Float(bits), Number::Float(f)) => float(f, *bits),
        _ => None,
    };
    v.filter(|v| t.accepts(v)).ok_or_else(|| out_of_range(t))
}

/// The value of the integer `n` for a site of type `t`, which the caller
/// checks it against; `None` if no value holds it.
fn integer(n: i128, _t: IntType) -> Option<Value> {
    i64::try_from(n).ok().map(Value::Int)
}

/// `f` rounded to a binary floating point type of `bits`; `None` past its
/// largest number.
fn float(f: f64, bits: u16) -> Option<Value> {
    let r = match bits {
        32 => f64::from(f as f32),
        16 if f.is_finite() && f != 0.0 => {
            // binary16: 11 significant bits, exponents -14 to 15.
            let exponent = ((f.to_bits() >> 52) & 0x7FF) as i32 - 1023;
            let ulp = 2f64.powi(exponent.max(-14) - 10);
            let r = (f / ulp).round_ties_even() * ulp;
            if float_cmp(r.abs(), 65504.0).is_gt() {
                return None;
            }
            r
        }
        _ => f,
    };
    (r.is_finite() || !f.is_finite()).then_some(Value::Float(r))
}

// Temporal values.

/// `v` as a value of the temporal type `t`.
fn to_temporal(v: &Value, t: &ValueType, site: &dyn Site) -> Result<Value, Error> {
    use TypeKind as K;
    if let Value::String(s) = v {
        let s = s.trim_matches(' ');
        let like = match t.kind() {
            K::Date => Value::Date(Date::constant(2000, 1, 1)),
            K::LocalTime => Value::LocalTime(Time::midnight()),
            K::ZonedTime => Value::ZonedTime(ZonedTime {
                time: Time::midnight(),
                offset: 0,
            }),
            K::LocalDateTime => Value::LocalDateTime(DateTime::constant(2000, 1, 1, 0, 0, 0, 0)),
            K::ZonedDateTime => Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(
                Timestamp::UNIX_EPOCH,
                jiff::tz::Offset::UTC,
            ))),
            _ => {
                return IsoDuration::parse(s)
                    .map(Value::from)
                    .filter(|d| t.accepts(d))
                    .ok_or_else(|| {
                        Error::new(
                            codes::C22G0H,
                            format!(
                                "invalid duration format: the string is not a value of type {t}"
                            ),
                        )
                    });
            }
        };
        return temporal::parse(&like, s).ok_or_else(|| {
            Error::new(
                codes::C22007,
                format!(
                    "invalid date, time, or datetime format: the string is not a value of type {t}"
                ),
            )
        });
    }
    // The clock reading of the value, and its zone if it has one.
    let zoned = |dt: DateTime| -> Result<Value, Error> {
        let z: Zoned = dt.to_zoned(site.zone()?).map_err(|_| overflow())?;
        Ok(Value::ZonedDateTime(Box::new(ZonedDateTime::new(z))))
    };
    Ok(match (v, t.kind()) {
        (Value::Date(d), K::LocalDateTime) => Value::LocalDateTime(d.to_datetime(Time::midnight())),
        (Value::Date(d), K::ZonedDateTime) => zoned(d.to_datetime(Time::midnight()))?,
        (Value::LocalDateTime(dt), K::Date) => Value::Date(dt.date()),
        (Value::LocalDateTime(dt), K::LocalTime) => Value::LocalTime(dt.time()),
        (Value::LocalDateTime(dt), K::ZonedDateTime) => zoned(*dt)?,
        (Value::LocalDateTime(dt), K::ZonedTime) => match zoned(*dt)? {
            Value::ZonedDateTime(z) => zoned_time(z.zoned()),
            other => other,
        },
        (Value::ZonedDateTime(z), K::Date) => Value::Date(z.zoned().date()),
        (Value::ZonedDateTime(z), K::LocalTime) => Value::LocalTime(z.zoned().time()),
        (Value::ZonedDateTime(z), K::LocalDateTime) => Value::LocalDateTime(z.zoned().datetime()),
        (Value::ZonedDateTime(z), K::ZonedTime) => zoned_time(z.zoned()),
        (Value::LocalTime(time), K::ZonedTime) => Value::ZonedTime(ZonedTime {
            time: *time,
            offset: site.zone()?.to_offset(site.now()).seconds(),
        }),
        (Value::ZonedTime(z), K::LocalTime) => Value::LocalTime(z.time),
        _ => return Err(forbidden(v, t)),
    })
}

fn zoned_time(z: &Zoned) -> Value {
    Value::ZonedTime(ZonedTime {
        time: z.time(),
        offset: z.offset().seconds(),
    })
}

/// The 22008 error of a datetime past the ends of the calendar.
fn overflow() -> Error {
    Error::new(
        codes::C22008,
        "datetime field overflow: the datetime is outside the supported range",
    )
}

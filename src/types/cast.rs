//! Conversion of a value to a declared type: `CAST` (GA05) and the
//! assignment to a site of a declared type (rmp #567; TS-21).
//!
//! * [`cast`] is what a text writes. A value that belongs to the target is
//!   returned as it is, NULL goes to every nullable type, and each other
//!   pair of a value and a type has one answer in the table below.
//! * [`assign`] is what a site with a declared type does with a value: a
//!   typed variable, a parameter, a column. A string changes to the declared
//!   length, an exact number to the declared scale of a decimal and a float
//!   to the declared precision; every other value must belong to the type.
//! * [`fit`] is the part of [`assign`] that adjusts, for a property,
//!   whose type the graph type checks afterwards.
//!
//! | From | To | Result |
//! |---|---|---|
//! | string | boolean, number | the literal it spells, spaces around it aside; 22018 |
//! | string | date, time, datetime | the lexical form of the type, in the session's zone when it states none; 22007 |
//! | string | duration | its lexical form, of the kind asked; 22G0H |
//! | boolean, number, date, time, datetime, duration | string | its lexical form |
//! | number | number | truncated towards zero for an integer, rounded to the nearest for a float, half away from zero for a decimal; 22003 |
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
use jiff::{Timestamp, Zoned};

use super::decimal::{MAX_DIGITS, coefficient};
use super::numeric::{self, Exact};
use super::temporal::Zone;
use super::value_type::{DecimalType, Elements, Fields, Length, TypeKind, ValueType, field};
use super::wide_float::Format;
use super::{Decimal, IsoDuration, Table, Value, ZonedDateTime, ZonedTime, lexical, temporal};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::expr::type_name;
use crate::sync::Arc;

/// The change of one row of a table, one value per column.
pub(crate) type RowChange<'a> = dyn FnMut(&mut [Value], &mut dyn Site) -> Result<(), Error> + 'a;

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
    fn zone(&self) -> Result<Zone, Error>;
    /// A table of the columns of `t` with its rows, in their order, each
    /// changed by `change`.
    ///
    /// # Errors
    ///
    /// Those of `change`, of the memory and of the spill file; 50N00 where no
    /// statement runs the conversion, which then meets no table.
    fn table(&mut self, t: &Arc<Table>, change: &mut RowChange<'_>) -> Result<Arc<Table>, Error> {
        let _ = (t, change);
        Err(crate::query::expr::internal(
            "a table converted without a statement",
        ))
    }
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
pub(crate) fn is_data_exception(e: &Error) -> bool {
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
    // An integer is a value of a decimal type and still becomes a decimal.
    let rescales = rescales(t);
    if !rescales && t.contains(&v, site)? {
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
                | Value::Numeric(_)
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
            if rescales {
                for m in ts {
                    if m.contains(&v, site)? {
                        return cast(v, m, site);
                    }
                }
            }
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
/// it: `v`, adjusted by [`fit`].
///
/// # Errors
///
/// 22004 for NULL to a `NOT NULL` site; 22003 for a number beyond the range
/// of the type; 22001 for a string that is too
/// long; 22G03 for a value of another type; the errors of `site`.
pub(crate) fn assign(v: Value, t: &ValueType, site: &mut dyn Site) -> Result<Value, Error> {
    if matches!(v, Value::Null) {
        return if t.contains(&v, site)? {
            Ok(v)
        } else {
            Err(null_refused(t))
        };
    }
    if !rescales(t) && t.contains(&v, site)? {
        return Ok(v);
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
        TypeKind::Decimal(_) => true,
        // FLOAT256 holds every float.
        TypeKind::Float(bits) => *bits != 256,
        TypeKind::List(t, _) => adjusts(t),
        TypeKind::Record(Some(fs)) | TypeKind::Table(fs) => fs.iter().any(|(_, t)| adjusts(t)),
        TypeKind::Union(ts) => ts.iter().any(adjusts),
        _ => false,
    }
}

/// Whether a value that belongs to `t` can still change for a site of that
/// type: a decimal takes the declared scale, and an integer becomes one.
pub(crate) fn rescales(t: &ValueType) -> bool {
    match t.kind() {
        TypeKind::Decimal(_) => true,
        TypeKind::List(t, _) => rescales(t),
        TypeKind::Record(Some(fs)) | TypeKind::Table(fs) => fs.iter().any(|(_, t)| rescales(t)),
        TypeKind::Union(ts) => ts.iter().any(rescales),
        _ => false,
    }
}

/// `v` with the strings in it cut or padded to the lengths `t` declares, the
/// exact numbers rounded to its scales and the floats to its precisions; a
/// value of another type is returned as it is.
///
/// # Errors
///
/// 22003 for a number beyond the range of its type; 22001 for a string that
/// loses more than padding; 22G03 for one shorter than a minimum, which only
/// a fixed length pads; the errors of `site`.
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
        (TypeKind::Decimal(d), v) if Exact::of(&v).is_some() => {
            decimal(&v, *d).ok_or_else(|| out_of_range(t))?
        }
        (TypeKind::Float(bits), v) if numeric::format(&v).is_some() => {
            numeric::to_format(&v, Format::of_bits(*bits)).ok_or_else(|| out_of_range(t))?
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
        (TypeKind::Table(fs), Value::Table(t)) => {
            let types: Option<Vec<&ValueType>> = t.columns().iter().map(|c| field(fs, c)).collect();
            // A table of other columns is of another type.
            let Some(types) = types.filter(|ts| ts.len() == fs.len()) else {
                return Ok(Value::Table(t));
            };
            Value::Table(site.table(&t, &mut |row, site| {
                for (v, t) in row.iter_mut().zip(&types) {
                    *v = fit(std::mem::replace(v, Value::Null), t, site)?;
                }
                Ok(())
            })?)
        }
        (TypeKind::Union(ts), v) => {
            for m in ts {
                if m.contains(&v, site)? {
                    return if rescales(m) { fit(v, m, site) } else { Ok(v) };
                }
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

/// The number that `s` spells, as a value of the numeric type `t`, at once in
/// the precision of the type. `None` for one outside its range.
///
/// # Errors
///
/// 22018 for a text that spells no number.
fn parse_number(s: &str, t: &ValueType) -> Result<Option<Value>, Error> {
    if let Some(f) = lexical::parse_float(s).filter(|f| !f.is_finite()) {
        return Ok(matches!(t.kind(), TypeKind::Float(_)).then_some(Value::Float(f)));
    }
    // `f64::from_str` accepts no other text of these characters than a
    // number.
    let numeric = s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
    if !numeric || s.parse::<f64>().is_err() {
        return Err(not_castable(t));
    }
    Ok(match t.kind() {
        // Every digit before the point, and no other.
        TypeKind::Int(_) => coefficient(s, 0, false).and_then(numeric::int),
        TypeKind::Float(bits) => lexical::wide_float(s, Format::of_bits(*bits)),
        TypeKind::Decimal(d) => decimal_text(s, *d),
        _ => None,
    })
}

/// The number that `text` writes as a decimal of type `t`, rounded half away
/// from zero (IA005). Without a type, at the largest scale that holds it.
fn decimal_text(text: &str, t: Option<DecimalType>) -> Option<Value> {
    let at = |scale| Decimal::from_big(&coefficient(text, scale, true)?, scale);
    match t {
        Some(t) => at(t.scale).filter(|d| d.digits() <= t.precision),
        None => Decimal::parse(text)
            .or_else(|| (0..=MAX_DIGITS).rev().find_map(at).map(|d| d.reduced())),
    }
    .map(Value::from)
}

/// The exact number `v` as a decimal of type `t`; `None` for a float and for
/// a number whose integer part does not fit.
fn decimal(v: &Value, t: Option<DecimalType>) -> Option<Value> {
    let x = Exact::of(v)?;
    match t {
        Some(t) => x.at_scale(t.scale).filter(|d| d.digits() <= t.precision),
        None => Decimal::from_big(&x.n, x.scale),
    }
    .map(Value::from)
}

/// `v` as a number of the numeric type `t`.
fn to_number(v: &Value, t: &ValueType) -> Result<Value, Error> {
    let n = match (t.kind(), v) {
        (_, Value::String(s)) => parse_number(s.trim_matches(' '), t)?,
        (_, v) if v.number().is_none() => return Err(forbidden(v, t)),
        // Truncated towards zero, as Neo4j's `toInteger`.
        (TypeKind::Int(_), v) => numeric::truncate(v).and_then(numeric::int),
        (TypeKind::Float(bits), v) => numeric::to_format(v, Format::of_bits(*bits)),
        // A float goes through its shortest text, as in zu: 0.1 is 0.1.
        (TypeKind::Decimal(d), v) => decimal(v, *d).or_else(|| match numeric::format(v) {
            Some(_) => decimal_text(&lexical::lexical(v), *d),
            None => None,
        }),
        _ => None,
    };
    n.filter(|n| t.accepts(n)).ok_or_else(|| out_of_range(t))
}

// Temporal values.

/// `v` as a value of the temporal type `t`.
fn to_temporal(v: &Value, t: &ValueType, site: &dyn Site) -> Result<Value, Error> {
    use TypeKind as K;
    // A local value in the session's zone (GS15).
    let zoned = |dt: DateTime| -> Result<Value, Error> {
        let z = site.zone()?.local(dt).map_err(|_| overflow())?;
        Ok(Value::ZonedDateTime(Box::new(z)))
    };
    let with_offset = |time: Time| -> Result<Value, Error> {
        Ok(Value::ZonedTime(ZonedTime {
            time,
            offset: site.zone()?.offset(site.now()).seconds(),
        }))
    };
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
        if let Some(v) = temporal::parse(&like, s) {
            return Ok(v);
        }
        // A text that states no zone.
        let local = match t.kind() {
            K::ZonedTime => temporal::parse_time(s),
            K::ZonedDateTime => temporal::parse_datetime(s),
            _ => None,
        };
        return match local {
            Some(Value::LocalTime(time)) => with_offset(time),
            Some(Value::LocalDateTime(dt)) => zoned(dt),
            _ => Err(Error::new(
                codes::C22007,
                format!(
                    "invalid date, time, or datetime format: the string is not a value of type {t}"
                ),
            )),
        };
    }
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
        (Value::LocalTime(time), K::ZonedTime) => with_offset(*time)?,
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

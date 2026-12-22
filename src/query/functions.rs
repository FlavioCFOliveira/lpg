//! The function table and its kernels (rmp #42): the functions of the
//! approved feature set (character strings of the mandatory surface,
//! `ABS` of a duration, the temporal functions of GV39, GV40 and GV41,
//! the list constructor and `TRIM` of a list (GV50), `CARDINALITY` (GF12)
//! and `SIZE` (GF13), rmp #202), the temporal arithmetic of
//! [`super::expr::arith`] and the components of temporal values
//! ([`component`], rmp #205).
//!
//! One row per function ([`TABLE`]): its name, its arity, whether it is
//! deterministic (a deterministic call on literals is folded by the
//! binder, [`super::expr::Expr::fold`]) and its kernel. A NULL argument
//! gives NULL, except for the functions that take none.
//!
//! The table layout (a `Signature` row per function with a determinism
//! flag and a kernel, folding of deterministic calls on literals) is
//! ported from zu @ `a821319` (<https://github.com/tamnd/zu>, Apache-2.0,
//! see `LICENSE-APACHE`), `crates/zu-query/src/functions.rs` (`Signature`,
//! `fold`, `string_kernel`, `trim_kernel`, `cut_kernel`,
//! `temporal_kernel`, `temporal_record`, `duration_between_kernel`).
//! Adapted: kernels take lpg's [`Value`] and compute through `jiff`
//! (TS-21); only the functions of the approved feature set are present;
//! errors are lpg's GQLSTATUS conditions.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Span, Timestamp, Unit};

use super::ast::NormalForm;
use super::exec::charge::shallow_bytes;
use super::expr::{ArithOp, Env, Expr, admit, invalid_type, negate_d2s, type_name};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::{DayToSecond, Value, ZonedDateTime, ZonedTime, limits, nanos_of_day, temporal};

/// A function of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Func {
    CharLength,
    Upper,
    Lower,
    Left,
    Right,
    Trim,
    Normalize(NormalForm),
    Abs,
    CurrentDate,
    CurrentTime,
    CurrentTimestamp,
    CurrentLocalTime,
    CurrentLocalTimestamp,
    Date,
    ZonedTime,
    LocalTime,
    ZonedDatetime,
    LocalDatetime,
    Duration,
    DurationBetween,
    DurationBetweenMonths,
    /// `[e, …]`, `LIST [e, …]`, `ARRAY [e, …]` (GV50): its arguments
    /// as a list, NULL elements kept.
    List,
    /// `TRIM(list, n)` (GV50): the list without its last `n` elements.
    TrimList,
    /// `CARDINALITY(list)` (GF12).
    Cardinality,
    /// `SIZE(list)` (GF13).
    Size,
    /// `PATH_LENGTH(path)` (GF04): the number of edges of a path.
    PathLength,
    /// `ELEMENTS(path)` (GF04): the nodes and edges of a path as a list.
    Elements,
    /// `PATH [n, e, n, …]` (GE06): a path of the listed elements, each
    /// edge joining its neighbours ([`path::value`]); any number of
    /// arguments.
    PathValue,
    /// The path value of a path variable (rmp #201), from its nodes,
    /// edges and the walks of its quantified steps in path order; any
    /// number of arguments. Not a GQL function: the planner writes it.
    PathJoin,
    /// Whether two edges, edge lists or paths share no edge: the
    /// different-edges check (ID086) of a quantified step. Not a GQL
    /// function: the binder writes it.
    EdgesDisjoint,
}

/// One row of the function table.
pub(crate) struct FnRow {
    /// The function.
    pub(crate) func: Func,
    /// Its GQL name.
    pub(crate) name: &'static str,
    /// Its number of arguments; 0 also for the list constructor, which
    /// takes any number and keeps NULL arguments as elements.
    pub(crate) arity: usize,
    /// Whether equal arguments always give equal results; read it through
    /// [`deterministic`].
    pub(crate) deterministic: bool,
    /// What its result may take.
    pub(crate) builds: Builds,
    /// The kernel: arguments and the statement clock to the result.
    pub(crate) kernel: fn(Func, &[Value], Timestamp) -> Result<Value, Error>,
}

macro_rules! rows {
    ($( $f:expr, $name:literal, $arity:literal, $det:literal, $b:ident, $k:ident; )*) => {
        /// The function table.
        pub(crate) static TABLE: &[FnRow] = &[
            $( FnRow { func: $f, name: $name, arity: $arity, deterministic: $det, builds: Builds::$b, kernel: $k }, )*
        ];
    };
}

rows! {
    Func::CharLength, "CHAR_LENGTH", 1, true, Fixed, string_kernel;
    Func::Upper, "UPPER", 1, true, Text, string_kernel;
    Func::Lower, "LOWER", 1, true, Text, string_kernel;
    Func::Left, "LEFT", 2, true, Part, cut_kernel;
    Func::Right, "RIGHT", 2, true, Part, cut_kernel;
    Func::Trim, "TRIM", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfc), "NORMALIZE(NFC)", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfd), "NORMALIZE(NFD)", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfkc), "NORMALIZE(NFKC)", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfkd), "NORMALIZE(NFKD)", 1, true, Text, string_kernel;
    Func::Abs, "ABS", 1, true, Fixed, abs_kernel;
    Func::CurrentDate, "CURRENT_DATE", 0, false, Fixed, now_kernel;
    Func::CurrentTime, "CURRENT_TIME", 0, false, Fixed, now_kernel;
    Func::CurrentTimestamp, "CURRENT_TIMESTAMP", 0, false, Fixed, now_kernel;
    Func::CurrentLocalTime, "LOCAL_TIME", 0, false, Fixed, now_kernel;
    Func::CurrentLocalTimestamp, "LOCAL_TIMESTAMP", 0, false, Fixed, now_kernel;
    Func::Date, "DATE", 1, true, Fixed, temporal_kernel;
    Func::ZonedTime, "ZONED_TIME", 1, true, Fixed, temporal_kernel;
    Func::LocalTime, "LOCAL_TIME", 1, true, Fixed, temporal_kernel;
    Func::ZonedDatetime, "ZONED_DATETIME", 1, true, Fixed, temporal_kernel;
    Func::LocalDatetime, "LOCAL_DATETIME", 1, true, Fixed, temporal_kernel;
    Func::Duration, "DURATION", 1, true, Fixed, temporal_kernel;
    Func::DurationBetween, "DURATION_BETWEEN", 2, true, Fixed, between_kernel;
    Func::DurationBetweenMonths, "DURATION_BETWEEN(YEAR TO MONTH)", 2, true, Fixed, between_kernel;
    Func::List, "LIST", 0, true, Arguments, list_kernel;
    Func::TrimList, "TRIM", 2, true, Part, list_kernel;
    Func::Cardinality, "CARDINALITY", 1, true, Fixed, list_kernel;
    Func::Size, "SIZE", 1, true, Fixed, list_kernel;
    Func::PathLength, "PATH_LENGTH", 1, true, Fixed, path_kernel;
    Func::Elements, "ELEMENTS", 1, true, Elements, path_kernel;
    Func::PathValue, "PATH", 0, false, Arguments, path_kernel;
    Func::PathJoin, "$PATH_JOIN", 0, true, All, path_kernel;
    Func::EdgesDisjoint, "$EDGES_DISJOINT", 2, true, All, path_kernel;
}

pub(crate) mod path;
use path::path_kernel;

/// The row of `f`.
pub(crate) fn row(f: Func) -> &'static FnRow {
    TABLE
        .iter()
        .find(|r| r.func == f)
        .expect("every function has a row")
}

/// Whether equal arguments always give equal results of `f` on `args`: the
/// flag of its row, except that a `ZONED_TIME` whose argument may be a
/// record may read a zone's offset at the statement clock (rmp #444).
pub(crate) fn deterministic(f: Func, args: &[Expr]) -> bool {
    row(f).deterministic
        && (f != Func::ZonedTime || matches!(args, [Expr::Lit(Value::String(_) | Value::Null)]))
}

/// Calls `f` on `args` at the statement clock `now`.
///
/// # Errors
///
/// The data exceptions of the kernel.
pub(crate) fn call(f: Func, args: &[Value], now: Timestamp) -> Result<Value, Error> {
    let r = row(f);
    if r.arity > 0 && args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    (r.kernel)(f, args, now)
}

/// What the result of a function may take beyond the 24 bytes of a value
/// (rmp #415).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Builds {
    /// Nothing, or a few bytes: a number, a boolean, a temporal value.
    Fixed,
    /// A text made of the text of the first argument.
    Text,
    /// A part of the list or the text that is the first argument.
    Part,
    /// A list of its arguments.
    Arguments,
    /// The elements of a path.
    Elements,
    /// The elements of all its arguments.
    All,
}

/// The bytes `f` allocates over `args` at most, its result included: a
/// kernel builds its result in a vector and then copies it to the shared
/// slice the value keeps.
fn room(f: Func, args: &[Value]) -> u64 {
    let slots = |n: usize| 16 + size_of::<Value>() as u64 * n as u64;
    match (row(f).builds, args.first()) {
        (Builds::Fixed, _) => 0,
        (Builds::Text, Some(Value::String(s))) => text_room(f, s),
        (Builds::Text | Builds::Part, first) => 3 * first.map_or(0, shallow_bytes),
        (Builds::Arguments, _) => 2 * slots(args.len()),
        (Builds::Elements, Some(Value::Path(p))) => 2 * slots(p.len()),
        (Builds::Elements, _) => 0,
        (Builds::All, _) => 3 * args.iter().map(|a| 8 + shallow_bytes(a)).sum::<u64>(),
    }
}

/// [`room`] of the functions of one text. Upper and lower case may lengthen
/// it, so the characters of a text that is not ASCII are counted first.
fn text_room(f: Func, s: &str) -> u64 {
    fn cased<I: Iterator<Item = char>>(s: &str, to: fn(char) -> I) -> usize {
        if s.is_ascii() {
            return s.len();
        }
        s.chars().flat_map(to).map(char::len_utf8).sum()
    }
    let built = match f {
        Func::Upper => cased(s, char::to_uppercase),
        Func::Lower => cased(s, char::to_lowercase),
        Func::Normalize(form) => return 2 * super::unicode::normalize_bytes(s, form),
        _ => s.len(),
    };
    // The text doubles as it grows.
    3 * built as u64
}

/// [`call`] in `env`: the memory it needs is charged before the kernel
/// runs, what its result does not keep is given back after, and a list keeps
/// to the limits of a value.
///
/// # Errors
///
/// As [`call`]; those of `env` for the memory; 22N11 for a list that nests
/// too deeply.
pub(crate) fn call_in(f: Func, args: &[Value], env: &mut dyn Env) -> Result<Value, Error> {
    let asked = room(f, args);
    // What it reads, for a function that walks a large argument and builds
    // nothing of its size.
    env.walk(args.iter().map(shallow_bytes).sum())?;
    env.charge(asked)?;
    let v = call(f, args, env.now())?;
    if asked > 0 {
        env.uncharge(asked.saturating_sub(shallow_bytes(&v)));
    }
    if f == Func::List {
        return admit(v, env);
    }
    Ok(v)
}

fn string_of(f: Func, v: &Value) -> Result<&str, Error> {
    match v {
        Value::String(s) => Ok(s),
        other => Err(invalid_type(&format!(
            "{} of {}",
            row(f).name,
            type_name(other)
        ))),
    }
}

fn string_kernel(f: Func, args: &[Value], _: Timestamp) -> Result<Value, Error> {
    let s = string_of(f, &args[0])?;
    Ok(match f {
        Func::CharLength => Value::Int(s.chars().count() as i64),
        Func::Upper => Value::string(&s.to_uppercase()),
        Func::Lower => Value::string(&s.to_lowercase()),
        // IV023, "Só U+0020": only U+0020 is trimmed.
        Func::Trim => Value::string(s.trim_matches(' ')),
        Func::Normalize(form) => Value::string(&super::unicode::normalize(s, form)),
        _ => {
            return Err(super::expr::internal(
                "a string kernel for another function",
            ));
        }
    })
}

/// `LEFT(s, n)`, `RIGHT(s, n)`: the first or last `n` characters; a
/// negative `n` raises 22011 "substring error".
fn cut_kernel(f: Func, args: &[Value], _: Timestamp) -> Result<Value, Error> {
    let s = string_of(f, &args[0])?;
    let n = match args[1] {
        Value::Int(n) => n,
        ref other => {
            return Err(invalid_type(&format!(
                "the length of {} is {}",
                row(f).name,
                type_name(other)
            )));
        }
    };
    let Ok(n) = usize::try_from(n) else {
        return Err(Error::new(
            codes::C22011,
            "substring error: a negative length",
        ));
    };
    let len = s.chars().count();
    let n = n.min(len);
    let out: String = if f == Func::Left {
        s.chars().take(n).collect()
    } else {
        s.chars().skip(len - n).collect()
    };
    Ok(Value::string(&out))
}

/// The list functions (GV50, GF12, GF13; rmp #202):
/// * the constructor: its arguments in order, NULL elements kept;
/// * `TRIM(list, n)`: the list without its last `n` elements, as SQL's
///   `TRIM_ARRAY` and PostgreSQL's `trim_array` (R-PG @ `71e406c`
///   `src/backend/utils/adt/arrayfuncs.c` `trim_array`: "removing the last
///   n elements"); an `n` below 0 or above the list's cardinality raises
///   22G0C, "list element error" (PostgreSQL raises SQL's "array subscript
///   error" there);
/// * `CARDINALITY(list)` and `SIZE(list)`: the number of elements, an
///   `INT64` (ID070).
///
/// A value that is not a list (and, for `TRIM`, a count that is not an
/// `INT64`) raises 22G03.
fn list_kernel(f: Func, args: &[Value], _: Timestamp) -> Result<Value, Error> {
    if f == Func::List {
        return Ok(Value::List(args.to_vec().into()));
    }
    let list = match &args[0] {
        Value::List(l) => l,
        other => {
            return Err(invalid_type(&format!(
                "{} of {}",
                row(f).name,
                type_name(other)
            )));
        }
    };
    Ok(match f {
        Func::Cardinality | Func::Size => Value::Int(list.len() as i64),
        Func::TrimList => {
            let n = match args[1] {
                Value::Int(n) => n,
                ref other => {
                    return Err(invalid_type(&format!(
                        "the count of TRIM of a list is {}",
                        type_name(other)
                    )));
                }
            };
            let keep = usize::try_from(n)
                .ok()
                .and_then(|n| list.len().checked_sub(n))
                .ok_or_else(|| {
                    Error::new(
                        codes::C22G0C,
                        format!(
                            "list element error: TRIM of a list removes 0 to {} elements",
                            list.len()
                        ),
                    )
                })?;
            Value::List(list[..keep].to_vec().into())
        }
        _ => return Err(super::expr::internal("a list kernel for another function")),
    })
}

/// `ABS` of a duration (GV41). `ABS` of a number is feature GF01, which is
/// not supported.
fn abs_kernel(_: Func, args: &[Value], _: Timestamp) -> Result<Value, Error> {
    match &args[0] {
        Value::YearToMonth(m) => m
            .checked_abs()
            .map(Value::YearToMonth)
            .ok_or_else(interval_overflow),
        Value::DayToSecond(d) => {
            if d.seconds < 0 {
                negate_d2s(*d).map(Value::DayToSecond)
            } else {
                Ok(Value::DayToSecond(*d))
            }
        }
        Value::Int(_) | Value::Float(_) => Err(super::features::unsupported("GF01")),
        other => Err(invalid_type(&format!("ABS of {}", type_name(other)))),
    }
}

fn interval_overflow() -> Error {
    Error::new(codes::C22015, "interval field overflow")
}

fn datetime_overflow() -> Error {
    Error::new(codes::C22008, "datetime field overflow")
}

/// The session's time zone displacement: UTC (ID048).
fn session_zone() -> TimeZone {
    TimeZone::fixed(Offset::UTC)
}

/// `CURRENT_DATE`, `CURRENT_TIME`, `CURRENT_TIMESTAMP`, `LOCAL_TIME`,
/// `LOCAL_TIMESTAMP`: the statement clock in the session's zone, UTC.
fn now_kernel(f: Func, _: &[Value], now: Timestamp) -> Result<Value, Error> {
    let z = now.to_zoned(session_zone());
    Ok(match f {
        Func::CurrentDate => Value::Date(z.date()),
        Func::CurrentTime => Value::ZonedTime(ZonedTime {
            time: z.time(),
            offset: 0,
        }),
        Func::CurrentTimestamp => {
            Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(now, Offset::UTC)))
        }
        Func::CurrentLocalTime => Value::LocalTime(z.time()),
        Func::CurrentLocalTimestamp => Value::LocalDateTime(z.datetime()),
        _ => return Err(super::expr::internal("a clock kernel for another function")),
    })
}

/// A value of the kind `f` constructs, for [`temporal::parse`].
fn like(f: Func) -> Value {
    match f {
        Func::Date => Value::Date(Date::constant(2000, 1, 1)),
        Func::LocalTime => Value::LocalTime(Time::midnight()),
        Func::ZonedTime => Value::ZonedTime(ZonedTime {
            time: Time::midnight(),
            offset: 0,
        }),
        Func::LocalDatetime => Value::LocalDateTime(DateTime::constant(2000, 1, 1, 0, 0, 0, 0)),
        _ => Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(
            Timestamp::UNIX_EPOCH,
            Offset::UTC,
        ))),
    }
}

/// `DATE`, `ZONED_TIME`, `LOCAL_TIME`, `ZONED_DATETIME`, `LOCAL_DATETIME`,
/// `DURATION` of a string (the lexical forms of TS-21) or of a record of
/// fields.
fn temporal_kernel(f: Func, args: &[Value], now: Timestamp) -> Result<Value, Error> {
    match &args[0] {
        Value::String(s) => {
            if f == Func::Duration {
                return temporal::parse_duration(s).ok_or_else(|| {
                    Error::new(
                        codes::C22G0H,
                        "invalid duration format: the text is not a duration",
                    )
                });
            }
            temporal::parse(&like(f), s).ok_or_else(|| {
                Error::new(
                    codes::C22007,
                    format!(
                        "invalid date, time, or datetime format: the text is not one of {}",
                        row(f).name
                    ),
                )
            })
        }
        Value::Record(fields) => {
            let fields: Vec<(String, Value)> = fields
                .iter()
                .map(|(n, v)| (n.to_ascii_lowercase(), v.clone()))
                .collect();
            // A repeated field would leave one of its values unused (rmp
            // #437).
            if limits::repeats(fields.iter().map(|(n, _)| n.as_str())) {
                return Err(invalid_field(
                    "a field is given twice (field names do not depend on case)",
                    f == Func::Duration,
                ));
            }
            if f == Func::Duration {
                duration_record(&fields)
            } else {
                temporal_record(f, &fields, now)
            }
        }
        other => Err(invalid_type(&format!(
            "{} of {}",
            row(f).name,
            type_name(other)
        ))),
    }
}

/// Why a field that a temporal function does not know is refused.
const UNKNOWN_FIELD: &str = "the record has a field the function does not take";

/// The error of a record field the function does not take: `what` says why.
/// It never holds the field's name, which can come from a parameter
/// (FR-OBS-002; rmp #401).
fn invalid_field(what: &str, duration: bool) -> Error {
    if duration {
        Error::new(
            codes::C22G07,
            format!("invalid duration function field name: {what}"),
        )
    } else {
        Error::new(
            codes::C22G05,
            format!("invalid date, time, or datetime function field name: {what}"),
        )
    }
}

fn invalid_value(what: &str) -> Error {
    Error::new(
        codes::C22G06,
        format!("invalid datetime function value: {what}"),
    )
}

/// The integer field `name` of a record, `default` if absent.
fn int_field(fields: &[(String, Value)], name: &str, default: i64) -> Result<i64, Error> {
    match fields.iter().find(|(n, _)| n == name) {
        None => Ok(default),
        Some((_, Value::Int(i))) => Ok(*i),
        Some((_, v)) => Err(invalid_value(&format!(
            "the field '{name}' is {}",
            type_name(v)
        ))),
    }
}

fn narrow<T: TryFrom<i64>>(v: i64, name: &str) -> Result<T, Error> {
    T::try_from(v).map_err(|_| invalid_value(&format!("the field '{name}' is out of range")))
}

/// The zone of a `timezone` field: an IANA name or an offset
/// ([`temporal::parse_offset`]).
fn zone_field(fields: &[(String, Value)]) -> Result<Option<(TimeZone, bool)>, Error> {
    match fields.iter().find(|(n, _)| n == "timezone") {
        None => Ok(None),
        Some((_, Value::String(s))) => {
            if let Some(tz) = temporal::zone(s) {
                return Ok(Some((tz, true)));
            }
            match temporal::parse_offset(s) {
                Some(o) => Ok(Some((TimeZone::fixed(o), false))),
                None => Err(invalid_value(
                    "the field 'timezone' is neither a zone name nor an offset",
                )),
            }
        }
        Some((_, v)) => Err(invalid_value(&format!(
            "the field 'timezone' is {}",
            type_name(v)
        ))),
    }
}

/// A temporal instant from record fields (Neo4j's component names: year,
/// month, day, hour, minute, second, nanosecond, timezone), or from an
/// instant since the Unix epoch ([`epoch_record`]).
///
/// A component may be omitted only when every smaller one is omitted too:
/// it then takes its lowest value. 22G06 for a gap, as Neo4j refuses it,
/// because the record does not say what the missing part is (rmp #442). A
/// named zone gives a time, which has no date, the offset the zone has at
/// `now`, the statement clock, as in Neo4j (rmp #444).
fn temporal_record(f: Func, fields: &[(String, Value)], now: Timestamp) -> Result<Value, Error> {
    if fields
        .iter()
        .any(|(n, _)| n == "epochmillis" || n == "epochseconds")
    {
        return epoch_record(f, fields);
    }
    let date_part = matches!(f, Func::Date | Func::LocalDatetime | Func::ZonedDatetime);
    let time_part = !matches!(f, Func::Date);
    let zoned = matches!(f, Func::ZonedTime | Func::ZonedDatetime);
    for (n, _) in fields {
        let ok = (date_part && matches!(n.as_str(), "year" | "month" | "day"))
            || (time_part && matches!(n.as_str(), "hour" | "minute" | "second" | "nanosecond"))
            || (zoned && n == "timezone");
        if !ok {
            return Err(invalid_field(UNKNOWN_FIELD, false));
        }
    }
    let components = [
        "year",
        "month",
        "day",
        "hour",
        "minute",
        "second",
        "nanosecond",
    ];
    let components = match (date_part, time_part) {
        (true, true) => &components[..],
        (true, false) => &components[..3],
        _ => &components[3..],
    };
    let mut missing = None;
    for c in components {
        let given = fields.iter().any(|(n, _)| n == c);
        match missing {
            Some(m) if given => {
                return Err(invalid_value(&format!(
                    "the field '{c}' is given without the field '{m}'"
                )));
            }
            None if !given => missing = Some(c),
            _ => {}
        }
    }
    let date = if date_part {
        let y = int_field(fields, "year", i64::MIN)?;
        if y == i64::MIN {
            return Err(invalid_value("the field 'year' is missing"));
        }
        Date::new(
            narrow(y, "year")?,
            narrow(int_field(fields, "month", 1)?, "month")?,
            narrow(int_field(fields, "day", 1)?, "day")?,
        )
        .map_err(|e| invalid_value(&e.to_string()))?
    } else {
        Date::constant(1970, 1, 1)
    };
    let time = Time::new(
        narrow(int_field(fields, "hour", 0)?, "hour")?,
        narrow(int_field(fields, "minute", 0)?, "minute")?,
        narrow(int_field(fields, "second", 0)?, "second")?,
        narrow(int_field(fields, "nanosecond", 0)?, "nanosecond")?,
    )
    .map_err(|e| invalid_value(&e.to_string()))?;
    let zone = zone_field(fields)?;
    Ok(match f {
        Func::Date => Value::Date(date),
        Func::LocalTime => Value::LocalTime(time),
        Func::LocalDatetime => Value::LocalDateTime(date.to_datetime(time)),
        Func::ZonedTime => {
            let offset = match zone {
                None => 0,
                Some((tz, _)) => tz.to_offset(now).seconds(),
            };
            Value::ZonedTime(ZonedTime { time, offset })
        }
        _ => {
            let (tz, named) = zone.unwrap_or((session_zone(), false));
            let z = date
                .to_datetime(time)
                .to_zoned(tz)
                .map_err(|e| invalid_value(&e.to_string()))?;
            if named {
                Value::ZonedDateTime(Box::new(ZonedDateTime::new(z)))
            } else {
                Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(
                    z.timestamp(),
                    z.offset(),
                )))
            }
        }
    })
}

/// A `ZONED_DATETIME`, `LOCAL_DATETIME` or `DATE` from an instant since
/// the Unix epoch, 1970-01-01T00:00:00Z (rmp #205; Neo4j's
/// `datetime({epochMillis: n})` and `datetime({epochSeconds: s,
/// nanosecond: n})`, Cypher Manual, "Temporal functions", orientation
/// only): `epochMillis` milliseconds, or `epochSeconds` seconds with an
/// optional `nanosecond`. A zoned date-time is at that instant in its
/// `timezone`, else in UTC as an offset-only value; a local date-time and
/// a date are the civil date-time and date of the instant in UTC. Any
/// other field, or both epoch fields, raises 22G05; a value that is not an
/// `INT64` raises 22G06; an instant outside the supported range raises
/// 22008.
fn epoch_record(f: Func, fields: &[(String, Value)]) -> Result<Value, Error> {
    let has = |name: &str| fields.iter().any(|(n, _)| n == name);
    if has("epochmillis") && has("epochseconds") {
        return Err(invalid_field("epochMillis with epochSeconds", false));
    }
    let zoned = f == Func::ZonedDatetime;
    if !matches!(f, Func::Date | Func::LocalDatetime | Func::ZonedDatetime) {
        return Err(invalid_field(
            if has("epochmillis") {
                "epochMillis"
            } else {
                "epochSeconds"
            },
            false,
        ));
    }
    for (n, _) in fields {
        let ok = matches!(n.as_str(), "epochmillis" | "epochseconds")
            || (n == "nanosecond" && has("epochseconds"))
            || (zoned && n == "timezone");
        if !ok {
            return Err(invalid_field(UNKNOWN_FIELD, false));
        }
    }
    let ts = if has("epochmillis") {
        Timestamp::from_millisecond(int_field(fields, "epochmillis", 0)?)
    } else {
        let nanos: i32 = narrow(int_field(fields, "nanosecond", 0)?, "nanosecond")?;
        if !(0..1_000_000_000).contains(&nanos) {
            return Err(invalid_value("the field 'nanosecond' is out of range"));
        }
        Timestamp::new(int_field(fields, "epochseconds", 0)?, nanos)
    }
    .map_err(|_| datetime_overflow())?;
    let utc = ts.to_zoned(session_zone());
    Ok(match f {
        Func::Date => Value::Date(utc.date()),
        Func::LocalDatetime => Value::LocalDateTime(utc.datetime()),
        _ => match zone_field(fields)? {
            Some((tz, true)) => Value::ZonedDateTime(Box::new(ZonedDateTime::new(ts.to_zoned(tz)))),
            Some((tz, false)) => {
                Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(ts, tz.to_offset(ts))))
            }
            None => Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(ts, Offset::UTC))),
        },
    })
}

/// The component `name` of a temporal value (rmp #205), read with the
/// property reference syntax `v.name` (`GQL.g4` `valueExpressionPrimary
/// PERIOD propertyName`). ISO/IEC 39075 defines no component accessor in
/// its grammar, so the names and their values are Neo4j's (Cypher Manual,
/// "Temporal values", "Accessing components of temporal instants";
/// orientation only), matched without regard to case as the record fields
/// of the temporal functions are:
/// * date part (`DATE`, `LOCAL DATETIME`, `ZONED DATETIME`): `year`,
///   `quarter`, `month`, `week` (ISO week), `weekYear` (ISO week-year),
///   `day`, `ordinalDay` (day of the year), `dayOfWeek` (ISO, Monday 1);
/// * time part (every type but `DATE`): `hour`, `minute`, `second`,
///   `millisecond`, `microsecond`, `nanosecond` (each within the second);
/// * zone (`ZONED TIME`, `ZONED DATETIME`): `timezone` (the zone name, or
///   the offset of an offset-only value), `offset` (`±hh:mm`, with
///   `:ss` when not 0), `offsetSeconds`;
/// * instant (`ZONED DATETIME`): `epochSeconds`, `epochMillis`.
///
/// `None` when `v` is not a temporal instant; 22G05 for a name the
/// value's type has no component of.
pub(crate) fn component(v: &Value, name: &str) -> Option<Result<Value, Error>> {
    let (date, time, offset, zdt) = match v {
        Value::Date(d) => (Some(*d), None, None, None),
        Value::LocalTime(t) => (None, Some(*t), None, None),
        Value::LocalDateTime(dt) => (Some(dt.date()), Some(dt.time()), None, None),
        Value::ZonedTime(z) => (None, Some(z.time), Some(z.offset), None),
        Value::ZonedDateTime(z) => (
            Some(z.zoned.date()),
            Some(z.zoned.time()),
            Some(z.zoned.offset().seconds()),
            Some(&**z),
        ),
        _ => return None,
    };
    let int = |i: i64| Some(Ok(Value::Int(i)));
    let n = name.to_ascii_lowercase();
    if let Some(d) = date {
        let w = d.iso_week_date();
        match n.as_str() {
            "year" => return int(d.year().into()),
            "quarter" => return int(((d.month() - 1) / 3 + 1).into()),
            "month" => return int(d.month().into()),
            "week" => return int(w.week().into()),
            "weekyear" => return int(w.year().into()),
            "day" => return int(d.day().into()),
            "ordinalday" => return int(d.day_of_year().into()),
            "dayofweek" => return int(d.weekday().to_monday_one_offset().into()),
            _ => {}
        }
    }
    if let Some(t) = time {
        let sub = i64::from(t.subsec_nanosecond());
        match n.as_str() {
            "hour" => return int(t.hour().into()),
            "minute" => return int(t.minute().into()),
            "second" => return int(t.second().into()),
            "millisecond" => return int(sub / 1_000_000),
            "microsecond" => return int(sub / 1_000),
            "nanosecond" => return int(sub),
            _ => {}
        }
    }
    if let Some(off) = offset {
        let text = || {
            let (sign, a) = if off < 0 { ('-', -off) } else { ('+', off) };
            let mut s = format!("{sign}{:02}:{:02}", a / 3600, a / 60 % 60);
            if a % 60 != 0 {
                s.push_str(&format!(":{:02}", a % 60));
            }
            s
        };
        match n.as_str() {
            "offset" => return Some(Ok(Value::string(&text()))),
            "offsetseconds" => return int(off.into()),
            "timezone" => {
                let name = zdt.and_then(ZonedDateTime::zone_name);
                return Some(Ok(Value::string(&name.map_or_else(text, str::to_string))));
            }
            _ => {}
        }
    }
    if let Some(z) = zdt {
        // Whole seconds and milliseconds rounded down, as Neo4j's
        // `epochSeconds` and `epochMillis` (Java `Instant.getEpochSecond`,
        // `toEpochMilli`); jiff's `as_second` and `as_millisecond`
        // truncate toward zero before 1970.
        let ts = z.zoned.timestamp();
        let (mut s, mut ns) = (ts.as_second(), ts.subsec_nanosecond());
        if ns < 0 {
            s -= 1;
            ns += 1_000_000_000;
        }
        match n.as_str() {
            "epochseconds" => return int(s),
            "epochmillis" => return int(s * 1000 + i64::from(ns) / 1_000_000),
            _ => {}
        }
    }
    Some(Err(Error::new(
        codes::C22G05,
        format!(
            "invalid date, time, or datetime function field name: {} has no component '{name}'",
            type_name(v)
        ),
    )))
}

/// A duration from record fields: years and months give a `DURATION(YEAR
/// TO MONTH)`; days, hours, minutes, seconds, milliseconds, microseconds
/// and nanoseconds a `DURATION(DAY TO SECOND)`; both kinds together raise
/// 22G07.
fn duration_record(fields: &[(String, Value)]) -> Result<Value, Error> {
    const YM: [&str; 2] = ["years", "months"];
    const DS: [(&str, i128); 7] = [
        ("days", 86_400_000_000_000),
        ("hours", 3_600_000_000_000),
        ("minutes", 60_000_000_000),
        ("seconds", 1_000_000_000),
        ("milliseconds", 1_000_000),
        ("microseconds", 1_000),
        ("nanoseconds", 1),
    ];
    let mut has_ym = false;
    let mut has_ds = false;
    for (n, _) in fields {
        if YM.contains(&n.as_str()) {
            has_ym = true;
        } else if DS.iter().any(|(d, _)| d == n) {
            has_ds = true;
        } else {
            return Err(invalid_field(UNKNOWN_FIELD, true));
        }
    }
    if has_ym && has_ds {
        return Err(invalid_field(
            "years or months with a day-to-second field",
            true,
        ));
    }
    if has_ym {
        let months = i128::from(int_field(fields, "years", 0)?) * 12
            + i128::from(int_field(fields, "months", 0)?);
        return i64::try_from(months)
            .map(Value::YearToMonth)
            .map_err(|_| interval_overflow());
    }
    let mut nanos: i128 = 0;
    for (n, scale) in DS {
        nanos += i128::from(int_field(fields, n, 0)?) * scale;
    }
    d2s_of_nanos(nanos).map(Value::DayToSecond)
}

fn d2s_of_nanos(n: i128) -> Result<DayToSecond, Error> {
    let s = i64::try_from(n.div_euclid(1_000_000_000)).map_err(|_| interval_overflow())?;
    DayToSecond::new(s, n.rem_euclid(1_000_000_000) as i64).ok_or_else(interval_overflow)
}

fn d2s_nanos(d: DayToSecond) -> i128 {
    i128::from(d.seconds) * 1_000_000_000 + i128::from(d.nanos)
}

fn signed(d: DayToSecond) -> SignedDuration {
    // `DayToSecond::new` keeps the nanoseconds in 0..1e9; jiff wants the
    // sign of both parts equal, which `new` normalises.
    SignedDuration::new(d.seconds, d.nanos as i32)
}

fn d2s_of(sd: SignedDuration) -> Result<DayToSecond, Error> {
    DayToSecond::new(sd.as_secs(), i64::from(sd.subsec_nanos())).ok_or_else(interval_overflow)
}

/// The instant-like position of a temporal value for `DURATION_BETWEEN`:
/// zoned values as instants, local values as civil date-times.
enum Point {
    Instant(Timestamp),
    Civil(DateTime),
    /// The nanoseconds of the day of a local time.
    LocalClock(i64),
    /// The nanoseconds of the day in UTC of a zoned time.
    ZonedClock(i64),
}

fn point_of(v: &Value) -> Option<Point> {
    Some(match v {
        Value::ZonedDateTime(z) => Point::Instant(z.zoned.timestamp()),
        Value::LocalDateTime(d) => Point::Civil(*d),
        Value::Date(d) => Point::Civil(d.to_datetime(Time::midnight())),
        Value::LocalTime(t) => Point::LocalClock(nanos_of_day(*t)),
        Value::ZonedTime(z) => Point::ZonedClock(z.nanos_of_day_utc()),
        _ => return None,
    })
}

/// `DURATION_BETWEEN(a, b)`: the duration from `a` to `b`, `DAY TO
/// SECOND` or, with the qualifier, `YEAR TO MONTH` (whole months). A local
/// value and a zoned one, in either order, raise 22G14: the local one
/// states no offset (rmp #446).
fn between_kernel(f: Func, args: &[Value], _: Timestamp) -> Result<Value, Error> {
    let (a, b) = (&args[0], &args[1]);
    let incompatible = || {
        Error::new(
            codes::C22G14,
            format!(
                "incompatible temporal instant unit groups: {} and {}",
                type_name(a),
                type_name(b)
            ),
        )
    };
    let (Some(pa), Some(pb)) = (point_of(a), point_of(b)) else {
        return Err(invalid_type(&format!(
            "DURATION_BETWEEN of {} and {}",
            type_name(a),
            type_name(b)
        )));
    };
    if f == Func::DurationBetweenMonths {
        let (ca, cb) = match (pa, pb) {
            (Point::Civil(x), Point::Civil(y)) => (x, y),
            (Point::Instant(x), Point::Instant(y)) => (
                x.to_zoned(TimeZone::UTC).datetime(),
                y.to_zoned(TimeZone::UTC).datetime(),
            ),
            _ => return Err(incompatible()),
        };
        let span = ca
            .until((Unit::Month, cb))
            .map_err(|_| interval_overflow())?;
        return Ok(Value::YearToMonth(i64::from(span.get_months())));
    }
    let sd = match (pa, pb) {
        (Point::Instant(x), Point::Instant(y)) => y.duration_since(x),
        (Point::Civil(x), Point::Civil(y)) => y.duration_since(x),
        (Point::LocalClock(x), Point::LocalClock(y))
        | (Point::ZonedClock(x), Point::ZonedClock(y)) => SignedDuration::from_nanos(y - x),
        _ => return Err(incompatible()),
    };
    d2s_of(sd).map(Value::DayToSecond)
}

/// Temporal arithmetic: an instant `±` a duration, a duration `±` a
/// duration of the same kind, a duration `*` an integer and `/` a nonzero
/// integer. A time of day wraps at 24 hours and ignores months. Other
/// operand types raise 22G03.
///
/// # Errors
///
/// As above; 22008 for an instant outside the supported range; 22015 for
/// a duration overflow; 22012 for a zero divisor.
pub(crate) fn temporal_arith(op: ArithOp, a: &Value, b: &Value) -> Result<Value, Error> {
    use Value as V;
    let bad = || {
        invalid_type(&format!(
            "{} {} {}",
            type_name(a),
            match op {
                ArithOp::Add => "+",
                ArithOp::Sub => "-",
                ArithOp::Mul => "*",
                ArithOp::Div => "/",
            },
            type_name(b)
        ))
    };
    match (op, a, b) {
        (ArithOp::Add | ArithOp::Sub, V::YearToMonth(x), V::YearToMonth(y)) => {
            let r = if op == ArithOp::Add {
                x.checked_add(*y)
            } else {
                x.checked_sub(*y)
            };
            r.map(V::YearToMonth).ok_or_else(interval_overflow)
        }
        (ArithOp::Add | ArithOp::Sub, V::DayToSecond(x), V::DayToSecond(y)) => {
            let (x, y) = (d2s_nanos(*x), d2s_nanos(*y));
            d2s_of_nanos(if op == ArithOp::Add { x + y } else { x - y }).map(V::DayToSecond)
        }
        (ArithOp::Mul, V::YearToMonth(m), V::Int(k))
        | (ArithOp::Mul, V::Int(k), V::YearToMonth(m)) => m
            .checked_mul(*k)
            .map(V::YearToMonth)
            .ok_or_else(interval_overflow),
        (ArithOp::Mul, V::DayToSecond(d), V::Int(k))
        | (ArithOp::Mul, V::Int(k), V::DayToSecond(d)) => {
            // Up to 2^63 s in nanoseconds times 2^63 passes `i128`.
            d2s_nanos(*d)
                .checked_mul(i128::from(*k))
                .ok_or_else(interval_overflow)
                .and_then(d2s_of_nanos)
                .map(V::DayToSecond)
        }
        (ArithOp::Div, V::YearToMonth(m), V::Int(k)) => {
            if *k == 0 {
                return Err(super::expr::division_by_zero());
            }
            m.checked_div(*k)
                .map(V::YearToMonth)
                .ok_or_else(interval_overflow)
        }
        (ArithOp::Div, V::DayToSecond(d), V::Int(k)) => {
            if *k == 0 {
                return Err(super::expr::division_by_zero());
            }
            d2s_of_nanos(d2s_nanos(*d) / i128::from(*k)).map(V::DayToSecond)
        }
        (ArithOp::Add, V::YearToMonth(_) | V::DayToSecond(_), _) if is_instant(b) => {
            shift(b, a, false)
        }
        (ArithOp::Add | ArithOp::Sub, _, V::YearToMonth(_) | V::DayToSecond(_))
            if is_instant(a) =>
        {
            shift(a, b, op == ArithOp::Sub)
        }
        _ => Err(bad()),
    }
}

fn is_instant(v: &Value) -> bool {
    matches!(
        v,
        Value::Date(_)
            | Value::LocalTime(_)
            | Value::LocalDateTime(_)
            | Value::ZonedTime(_)
            | Value::ZonedDateTime(_)
    )
}

/// `instant ± duration`.
fn shift(instant: &Value, duration: &Value, minus: bool) -> Result<Value, Error> {
    let (months, d2s) = match *duration {
        Value::YearToMonth(m) => (
            m,
            DayToSecond {
                seconds: 0,
                nanos: 0,
            },
        ),
        Value::DayToSecond(d) => (0, d),
        _ => return Err(super::expr::internal("a shift by a non-duration")),
    };
    let (months, d2s) = if minus {
        (
            months.checked_neg().ok_or_else(interval_overflow)?,
            negate_d2s(d2s)?,
        )
    } else {
        (months, d2s)
    };
    // A date has no time-of-day units and a time no year or month units:
    // a shift by them raises 22G14, incompatible temporal instant unit
    // groups (gql-compat `condition/22014/incompatible-temporal-units`,
    // ISO subclauses 20.26, 20.28).
    let sub_day = d2s.seconds % 86_400 != 0 || d2s.nanos != 0;
    let incompatible = match instant {
        Value::Date(_) => sub_day,
        Value::LocalTime(_) | Value::ZonedTime(_) => months != 0,
        _ => false,
    };
    if incompatible {
        return Err(Error::new(
            codes::C22G14,
            format!(
                "incompatible temporal instant unit groups: {} and {}",
                type_name(instant),
                type_name(duration)
            ),
        ));
    }
    let months: i32 = i32::try_from(months).map_err(|_| datetime_overflow())?;
    let span = Span::new()
        .try_months(months)
        .map_err(|_| datetime_overflow())?;
    let sd = signed(d2s);
    let civil = |dt: DateTime| -> Result<DateTime, Error> {
        dt.checked_add(span)
            .and_then(|d| d.checked_add(sd))
            .map_err(|_| datetime_overflow())
    };
    Ok(match instant {
        Value::Date(d) => Value::Date(civil(d.to_datetime(Time::midnight()))?.date()),
        Value::LocalDateTime(d) => Value::LocalDateTime(civil(*d)?),
        Value::LocalTime(t) => Value::LocalTime(t.wrapping_add(sd)),
        Value::ZonedTime(z) => Value::ZonedTime(ZonedTime {
            time: z.time.wrapping_add(sd),
            offset: z.offset,
        }),
        Value::ZonedDateTime(z) => {
            let shifted = z
                .zoned
                .checked_add(span)
                .and_then(|x| x.checked_add(sd))
                .map_err(|_| datetime_overflow())?;
            let mut out = (**z).clone();
            out.zoned = shifted;
            Value::ZonedDateTime(Box::new(out))
        }
        _ => return Err(super::expr::internal("a shift of a non-instant")),
    })
}

#[cfg(test)]
mod charge_tests;
#[cfg(test)]
mod tests;

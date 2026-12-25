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
use jiff::tz::AmbiguousOffset;
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Span, Timestamp, Zoned};

use super::ast::{NormalForm, TrimSpecification};
use super::exec::charge::shallow_bytes;
use super::expr::{ArithOp, Env, Expr, admit, as_f64, invalid_type, type_name};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::{IsoDuration, Value, ZonedDateTime, ZonedTime, limits, nanos_of_day, temporal};

/// A function of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Func {
    CharLength,
    Upper,
    Lower,
    Left,
    Right,
    /// `TRIM(s)`.
    Trim,
    /// `TRIM([LEADING | TRAILING | BOTH] [c] FROM s)` (GF06, GF07), or with
    /// `true` `LTRIM`, `RTRIM`, `BTRIM` (GF05), which remove every character
    /// of a set. Its arguments are the string and, if written, `c` or the
    /// set.
    TrimOf(TrimSpecification, bool),
    /// `BYTE_LENGTH`, `OCTET_LENGTH` (GV35).
    ByteLength,
    Normalize(NormalForm),
    /// `ABS` of a number (GF01) or a duration (GV41).
    Abs,
    /// The other numeric functions (GF01 to GF03).
    Math(Math),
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
    DurationBetweenSeconds,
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
    /// `GRAPH x` (GE01): its argument, which must be a graph.
    GraphRef,
    /// `TABLE x` (GE02): its argument, which must be a binding table.
    TableRef,
}

/// One row of the function table.
pub(crate) struct FnRow {
    /// The function.
    pub(crate) func: Func,
    /// Its GQL name.
    pub(crate) name: &'static str,
    /// Its number of arguments, which the trim functions may exceed by one;
    /// 0 also for the list constructor, which
    /// takes any number and keeps NULL arguments as elements.
    pub(crate) arity: usize,
    /// Whether equal arguments always give equal results; read it through
    /// [`deterministic`].
    pub(crate) deterministic: bool,
    /// What its result may take.
    pub(crate) builds: Builds,
    /// The kernel: arguments and the statement's clock to the result.
    pub(crate) kernel: fn(Func, &[Value], &Clock<'_>) -> Result<Value, Error>,
}

/// The clock of a statement: the instant and the time zone its functions
/// read.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock<'a> {
    /// The instant every current-time function of the statement reads.
    pub(crate) now: Timestamp,
    /// The session's time zone ([`Env::zone`]).
    pub(crate) zone: Option<&'a TimeZone>,
}

impl Clock<'_> {
    /// The session's time zone.
    ///
    /// # Errors
    ///
    /// 50N00 when a constant is folded, which has no session: the
    /// expression is then evaluated when the statement runs.
    fn zone(&self) -> Result<&TimeZone, Error> {
        self.zone
            .ok_or_else(|| super::expr::internal("a time zone read without a session"))
    }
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
    Func::Trim, "TRIM", 1, true, Part, trim_kernel;
    Func::TrimOf(TrimSpecification::Leading, false), "TRIM", 1, true, Part, trim_kernel;
    Func::TrimOf(TrimSpecification::Trailing, false), "TRIM", 1, true, Part, trim_kernel;
    Func::TrimOf(TrimSpecification::Both, false), "TRIM", 1, true, Part, trim_kernel;
    Func::TrimOf(TrimSpecification::Leading, true), "LTRIM", 1, true, Part, trim_kernel;
    Func::TrimOf(TrimSpecification::Trailing, true), "RTRIM", 1, true, Part, trim_kernel;
    Func::TrimOf(TrimSpecification::Both, true), "BTRIM", 1, true, Part, trim_kernel;
    Func::ByteLength, "OCTET_LENGTH", 1, true, Fixed, byte_length_kernel;
    Func::Normalize(NormalForm::Nfc), "NORMALIZE(NFC)", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfd), "NORMALIZE(NFD)", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfkc), "NORMALIZE(NFKC)", 1, true, Text, string_kernel;
    Func::Normalize(NormalForm::Nfkd), "NORMALIZE(NFKD)", 1, true, Text, string_kernel;
    Func::Abs, "ABS", 1, true, Fixed, exact_kernel;
    Func::Math(Math::Floor), "FLOOR", 1, true, Fixed, exact_kernel;
    Func::Math(Math::Ceil), "CEIL", 1, true, Fixed, exact_kernel;
    Func::Math(Math::Mod), "MOD", 2, true, Fixed, pair_kernel;
    Func::Math(Math::Power), "POWER", 2, true, Fixed, pair_kernel;
    Func::Math(Math::Log), "LOG", 2, true, Fixed, pair_kernel;
    Func::Math(Math::Sqrt), "SQRT", 1, true, Fixed, real_kernel;
    Func::Math(Math::Exp), "EXP", 1, true, Fixed, real_kernel;
    Func::Math(Math::Ln), "LN", 1, true, Fixed, real_kernel;
    Func::Math(Math::Log10), "LOG10", 1, true, Fixed, real_kernel;
    Func::Math(Math::Sin), "SIN", 1, true, Fixed, real_kernel;
    Func::Math(Math::Cos), "COS", 1, true, Fixed, real_kernel;
    Func::Math(Math::Tan), "TAN", 1, true, Fixed, real_kernel;
    Func::Math(Math::Cot), "COT", 1, true, Fixed, real_kernel;
    Func::Math(Math::Sinh), "SINH", 1, true, Fixed, real_kernel;
    Func::Math(Math::Cosh), "COSH", 1, true, Fixed, real_kernel;
    Func::Math(Math::Tanh), "TANH", 1, true, Fixed, real_kernel;
    Func::Math(Math::Asin), "ASIN", 1, true, Fixed, real_kernel;
    Func::Math(Math::Acos), "ACOS", 1, true, Fixed, real_kernel;
    Func::Math(Math::Atan), "ATAN", 1, true, Fixed, real_kernel;
    Func::Math(Math::Degrees), "DEGREES", 1, true, Fixed, real_kernel;
    Func::Math(Math::Radians), "RADIANS", 1, true, Fixed, real_kernel;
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
    Func::DurationBetweenSeconds, "DURATION_BETWEEN(DAY TO SECOND)", 2, true, Fixed, between_kernel;
    Func::List, "LIST", 0, true, Arguments, list_kernel;
    Func::TrimList, "TRIM", 2, true, Part, list_kernel;
    Func::Cardinality, "CARDINALITY", 1, true, Fixed, list_kernel;
    Func::Size, "SIZE", 1, true, Fixed, list_kernel;
    Func::PathLength, "PATH_LENGTH", 1, true, Fixed, path_kernel;
    Func::Elements, "ELEMENTS", 1, true, Elements, path_kernel;
    Func::PathValue, "PATH", 0, false, Arguments, path_kernel;
    Func::PathJoin, "$PATH_JOIN", 0, true, All, path_kernel;
    Func::EdgesDisjoint, "$EDGES_DISJOINT", 2, true, All, path_kernel;
    Func::GraphRef, "GRAPH", 1, true, Fixed, reference_kernel;
    Func::TableRef, "TABLE", 1, true, Fixed, reference_kernel;
}

pub(crate) mod math;
pub(crate) mod path;
pub(crate) use math::Math;
use math::{exact_kernel, pair_kernel, real_kernel};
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

/// Calls `f` on `args` at the statement's `clock`.
///
/// # Errors
///
/// The data exceptions of the kernel.
pub(crate) fn call(f: Func, args: &[Value], clock: &Clock<'_>) -> Result<Value, Error> {
    let r = row(f);
    if r.arity > 0 && args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    (r.kernel)(f, args, clock)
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
    if let (Func::TrimOf(..), [s, set]) = (f, args) {
        // The characters of the set, 4 bytes each.
        return 3 * shallow_bytes(s) + 4 * shallow_bytes(set);
    }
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
    let clock = Clock {
        now: env.now(),
        zone: env.zone(),
    };
    let v = call(f, args, &clock)?;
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

fn string_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    let s = string_of(f, &args[0])?;
    Ok(match f {
        Func::CharLength => Value::Int(s.chars().count() as i64),
        Func::Upper => Value::string(&s.to_uppercase()),
        Func::Lower => Value::string(&s.to_lowercase()),
        Func::Normalize(form) => Value::string(&super::unicode::normalize(s, form)),
        _ => {
            return Err(super::expr::internal(
                "a string kernel for another function",
            ));
        }
    })
}

/// `BYTE_LENGTH`, `OCTET_LENGTH`: the octets of a byte string, or of a
/// character string in UTF-8.
fn byte_length_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    Ok(Value::Int(match &args[0] {
        Value::Bytes(b) => b.len() as i64,
        s => string_of(f, s)?.len() as i64,
    }))
}

/// The trim functions. The default character is U+0020 alone (IV023, "Só
/// U+0020"), the default octet X'00'.
// Ported from zu @ a821319 crates/zu-query/src/functions.rs `trim_kernel`,
// `trim_bytes` (Apache-2.0). Adapted: `TRIM(s)` too, and an operand of
// another string type than the source fails with 22G03.
fn trim_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    let (side, set) = match f {
        Func::Trim => (TrimSpecification::Both, false),
        Func::TrimOf(side, set) => (side, set),
        _ => return Err(super::expr::internal("a trim kernel for another function")),
    };
    let (front, back) = (
        side != TrimSpecification::Trailing,
        side != TrimSpecification::Leading,
    );
    let one = |n: usize| {
        if set || n == 1 {
            Ok(())
        } else {
            Err(Error::new(
                codes::C22027,
                "trim error: TRIM removes one character or octet",
            ))
        }
    };
    let mismatch = |v: &Value| {
        invalid_type(&format!(
            "{} of {} from {}",
            row(f).name,
            type_name(v),
            type_name(&args[0])
        ))
    };
    if let Value::Bytes(b) = &args[0] {
        let octets: &[u8] = match args.get(1) {
            None => &[0],
            Some(Value::Bytes(o)) => o,
            Some(other) => return Err(mismatch(other)),
        };
        one(octets.len())?;
        let mut out: &[u8] = b;
        while front
            && let [first, rest @ ..] = out
            && octets.contains(first)
        {
            out = rest;
        }
        while back
            && let [rest @ .., last] = out
            && octets.contains(last)
        {
            out = rest;
        }
        return Ok(Value::Bytes(out.into()));
    }
    let mut out = string_of(f, &args[0])?;
    let chars: Vec<char> = match args.get(1) {
        None => vec![' '],
        Some(Value::String(c)) => {
            // More than one is refused before they are collected.
            one(c.chars().take(2).count())?;
            let mut chars: Vec<char> = c.chars().collect();
            chars.sort_unstable();
            chars.dedup();
            chars
        }
        Some(other) => return Err(mismatch(other)),
    };
    let trimmed = |c: char| chars.binary_search(&c).is_ok();
    if front {
        out = out.trim_start_matches(trimmed);
    }
    if back {
        out = out.trim_end_matches(trimmed);
    }
    Ok(Value::string(out))
}

/// `LEFT(s, n)`, `RIGHT(s, n)`: the first or last `n` characters, or octets
/// of a byte string; a negative `n` raises 22011 "substring error".
fn cut_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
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
    if let Value::Bytes(b) = &args[0] {
        let n = n.min(b.len());
        return Ok(Value::Bytes(match f {
            Func::Left => b[..n].into(),
            _ => b[b.len() - n..].into(),
        }));
    }
    let s = string_of(f, &args[0])?;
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
///   `INT64` (ID070); `CARDINALITY(path)` too, the nodes and edges of the
///   path, the fields of a record and the rows of a binding table
///   (`<cardinality expression argument>`).
///
/// A value that is not a list (and, for `TRIM`, a count that is not an
/// `INT64`) raises 22G03.
fn list_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    if f == Func::List {
        return Ok(Value::List(args.to_vec().into()));
    }
    let list = match &args[0] {
        Value::List(l) => l,
        // The number of rows.
        Value::Table(t) if f == Func::Cardinality => return Ok(Value::Int(t.len() as i64)),
        Value::Path(ids) if f == Func::Cardinality => return Ok(Value::Int(ids.len() as i64)),
        // The number of fields, as in zu @ a821319
        // `crates/zu-query/src/functions.rs`.
        Value::Record(r) if f == Func::Cardinality => return Ok(Value::Int(r.len() as i64)),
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

/// The 22015 "interval field overflow" error.
pub(crate) fn interval_overflow() -> Error {
    Error::new(codes::C22015, "interval field overflow")
}

/// The duration `d`, or 22015 if it is out of range.
pub(crate) fn duration(d: Option<IsoDuration>) -> Result<Value, Error> {
    d.map(Value::from).ok_or_else(interval_overflow)
}

fn datetime_overflow() -> Error {
    Error::new(codes::C22008, "datetime field overflow")
}

/// The zoned date-time of `z`: with the name of its zone if that is a named
/// one, else with its offset alone.
fn zoned_value(z: Zoned) -> Value {
    Value::ZonedDateTime(Box::new(if z.time_zone().iana_name().is_some() {
        ZonedDateTime::new(z)
    } else {
        ZonedDateTime::with_offset(z.timestamp(), z.offset())
    }))
}

/// `CURRENT_DATE`, `CURRENT_TIME`, `CURRENT_TIMESTAMP`, `LOCAL_TIME`,
/// `LOCAL_TIMESTAMP`: the statement clock in the session's zone.
fn now_kernel(f: Func, _: &[Value], clock: &Clock<'_>) -> Result<Value, Error> {
    let z = clock.now.to_zoned(clock.zone()?.clone());
    Ok(match f {
        Func::CurrentDate => Value::Date(z.date()),
        Func::CurrentTime => Value::ZonedTime(ZonedTime {
            time: z.time(),
            offset: z.offset().seconds(),
        }),
        Func::CurrentTimestamp => zoned_value(z),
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
/// fields. A zoned value whose text or record states no zone is in the
/// session's.
fn temporal_kernel(f: Func, args: &[Value], clock: &Clock<'_>) -> Result<Value, Error> {
    match &args[0] {
        Value::String(s) => {
            if f == Func::Duration {
                return IsoDuration::parse(s).map(Value::from).ok_or_else(|| {
                    Error::new(
                        codes::C22G0H,
                        "invalid duration format: the text is not a duration",
                    )
                });
            }
            if let Some(v) = temporal::parse(&like(f), s) {
                return Ok(v);
            }
            let local = match f {
                Func::ZonedTime => temporal::parse_time(s),
                Func::ZonedDatetime => temporal::parse_datetime(s),
                _ => None,
            };
            match local {
                Some(v) => in_session_zone(v, clock),
                None => Err(Error::new(
                    codes::C22007,
                    format!(
                        "invalid date, time, or datetime format: the text is not one of {}",
                        row(f).name
                    ),
                )),
            }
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
                temporal_record(f, &fields, clock)
            }
        }
        other => Err(invalid_type(&format!(
            "{} of {}",
            row(f).name,
            type_name(other)
        ))),
    }
}

/// The zoned value of the local time or date-time `v` in the session's zone:
/// a time takes the offset the zone has at the statement clock, and a
/// date-time that the zone skips or repeats is read as
/// [`temporal::parse_datetime`] reads it.
fn in_session_zone(v: Value, clock: &Clock<'_>) -> Result<Value, Error> {
    let zone = clock.zone()?;
    match v {
        Value::LocalTime(time) => Ok(Value::ZonedTime(ZonedTime {
            time,
            offset: zone.to_offset(clock.now).seconds(),
        })),
        Value::LocalDateTime(dt) => dt
            .to_zoned(zone.clone())
            .map(zoned_value)
            .map_err(|_| datetime_overflow()),
        _ => Err(super::expr::internal("a local value expected")),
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

/// The zone of a `timezone` field ([`temporal::zone_of`]).
fn zone_field(fields: &[(String, Value)]) -> Result<Option<TimeZone>, Error> {
    match fields.iter().find(|(n, _)| n == "timezone") {
        None => Ok(None),
        Some((_, Value::String(s))) => temporal::zone_of(s).map(Some).ok_or_else(|| {
            invalid_value("the field 'timezone' is neither a zone name nor an offset")
        }),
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
/// the statement clock, as in Neo4j (rmp #444). Without a `timezone` field a
/// zoned value is in the session's zone.
fn temporal_record(f: Func, fields: &[(String, Value)], clock: &Clock<'_>) -> Result<Value, Error> {
    if fields
        .iter()
        .any(|(n, _)| n == "epochmillis" || n == "epochseconds")
    {
        return epoch_record(f, fields, clock);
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
            let offset = match &zone {
                None => clock.zone()?,
                Some(tz) => tz,
            }
            .to_offset(clock.now)
            .seconds();
            Value::ZonedTime(ZonedTime { time, offset })
        }
        _ => {
            let tz = match zone {
                None => clock.zone()?.clone(),
                Some(tz) => tz,
            };
            date.to_datetime(time)
                .to_zoned(tz)
                .map(zoned_value)
                .map_err(|e| invalid_value(&e.to_string()))?
        }
    })
}

/// A `ZONED_DATETIME`, `LOCAL_DATETIME` or `DATE` from an instant since
/// the Unix epoch, 1970-01-01T00:00:00Z (rmp #205; Neo4j's
/// `datetime({epochMillis: n})` and `datetime({epochSeconds: s,
/// nanosecond: n})`, Cypher Manual, "Temporal functions", orientation
/// only): `epochMillis` milliseconds, or `epochSeconds` seconds with an
/// optional `nanosecond`. A zoned date-time is at that instant in its
/// `timezone`, else in the session's zone; a local date-time and a date are the civil date-time and date of the instant in UTC. Any
/// other field, or both epoch fields, raises 22G05; a value that is not an
/// `INT64` raises 22G06; an instant outside the supported range raises
/// 22008.
fn epoch_record(f: Func, fields: &[(String, Value)], clock: &Clock<'_>) -> Result<Value, Error> {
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
    let utc = ts.to_zoned(TimeZone::fixed(Offset::UTC));
    Ok(match f {
        Func::Date => Value::Date(utc.date()),
        Func::LocalDatetime => Value::LocalDateTime(utc.datetime()),
        _ => zoned_value(ts.to_zoned(match zone_field(fields)? {
            Some(tz) => tz,
            None => clock.zone()?.clone(),
        })),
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
/// * duration (`DURATION`, rmp #451): `years`, `quarters`, `months`;
///   `weeks`, `days`; `hours`, `minutes`, `seconds`, `milliseconds`,
///   `microseconds`, `nanoseconds`, each the whole of its group (months,
///   days, seconds) in that unit; `quartersOfYear`, `monthsOfYear`,
///   `monthsOfQuarter`, `daysOfWeek`, `minutesOfHour`, `secondsOfMinute`,
///   `millisecondsOfSecond`, `microsecondsOfSecond`,
///   `nanosecondsOfSecond`, the rest within the larger unit.
///
/// `None` when `v` is not a temporal value; 22G05 for a name the value's
/// type has no component of, 22G07 if it is a duration; 22015 for a
/// component of a duration outside `INT64`.
pub(crate) fn component(v: &Value, name: &str) -> Option<Result<Value, Error>> {
    if let Value::Duration(d) = v {
        return Some(match d.component(&name.to_ascii_lowercase()) {
            Some(Some(i)) => Ok(Value::Int(i)),
            Some(None) => Err(interval_overflow()),
            None => Err(invalid_field(
                &format!("a DURATION has no component '{name}'"),
                true,
            )),
        });
    }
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

/// A duration from record fields (rmp #451): `years`, `months`, `weeks`,
/// `days`, `hours`, `minutes`, `seconds`, `milliseconds`, `microseconds`
/// and `nanoseconds`, each an integer or a float. A NULL field is as an
/// absent one. Integers are summed exactly; with a float among them the
/// fractions go to the smaller units ([`IsoDuration::from_floats`]).
///
/// # Errors
///
/// 22G07 for another field and for no field that is not NULL; 22G06 for a
/// value that is not a number; 22015 for a duration out of range.
fn duration_record(fields: &[(String, Value)]) -> Result<Value, Error> {
    // Each field's component (months, days, seconds, nanoseconds) and its
    // size in it.
    const FIELDS: [(&str, usize, i64); 10] = [
        ("years", 0, 12),
        ("months", 0, 1),
        ("weeks", 1, 7),
        ("days", 1, 1),
        ("hours", 2, 3_600),
        ("minutes", 2, 60),
        ("seconds", 2, 1),
        ("milliseconds", 3, 1_000_000),
        ("microseconds", 3, 1_000),
        ("nanoseconds", 3, 1),
    ];
    let known = |n: &str| FIELDS.iter().any(|(f, ..)| *f == n);
    if !fields.iter().all(|(n, _)| known(n)) {
        return Err(invalid_field(UNKNOWN_FIELD, true));
    }
    if fields.iter().all(|(_, v)| v.is_null()) {
        return Err(invalid_field("no field has a value", true));
    }
    let mut whole = Some([0i64; 4]);
    let mut parts = [0f64; 4];
    let mut float = false;
    // In the order of the table: the sum of floats depends on it.
    for (name, at, size) in FIELDS {
        let Some((_, v)) = fields.iter().find(|(n, _)| n == name) else {
            continue;
        };
        match v {
            Value::Null => continue,
            Value::Int(i) => {
                whole = whole.and_then(|mut w| {
                    w[at] = w[at].checked_add(i.checked_mul(size)?)?;
                    Some(w)
                });
            }
            Value::Float(_) | Value::Numeric(_) => float = true,
            _ => {
                return Err(invalid_value(&format!(
                    "the field '{name}' is {}",
                    type_name(v)
                )));
            }
        }
        parts[at] += as_f64(v) * size as f64;
    }
    duration(if float {
        IsoDuration::from_floats(parts)
    } else {
        whole.and_then(|[m, d, s, n]| IsoDuration::new(m, d, s, n))
    })
}

/// The position of a temporal instant for `DURATION_BETWEEN`: a date is
/// its midnight.
enum Point {
    Zoned(Zoned),
    Civil(DateTime),
    /// The nanoseconds of the day of a local time.
    LocalClock(i64),
    /// The nanoseconds of the day in UTC of a zoned time.
    ZonedClock(i64),
}

fn point_of(v: &Value) -> Option<Point> {
    Some(match v {
        Value::ZonedDateTime(z) => Point::Zoned(z.zoned.clone()),
        Value::LocalDateTime(d) => Point::Civil(*d),
        Value::Date(d) => Point::Civil(d.to_datetime(Time::midnight())),
        Value::LocalTime(t) => Point::LocalClock(nanos_of_day(*t)),
        Value::ZonedTime(z) => Point::ZonedClock(z.nanos_of_day_utc()),
        _ => return None,
    })
}

/// `DURATION_BETWEEN(a, b)`: the duration from `a` to `b` (rmp #451).
///
/// - Without a qualifier: the whole months, then the whole days, then the
///   rest in seconds and nanoseconds.
/// - `YEAR TO MONTH`: the whole months alone.
/// - `DAY TO SECOND`: the elapsed seconds and nanoseconds alone; a day of
///   a zone that changes its offset is not 86 400 of them.
///
/// The months and days between two zoned date-times are counted on the
/// clocks of the zone of `a`. Two times have only seconds. A local value
/// and a zoned one, or a time and a date, in either order, raise 22G14:
/// one of them lacks what the other states (rmp #446).
fn between_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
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
    let (mut months, mut days) = (0, 0);
    let rest = match (pa, pb) {
        (Point::Zoned(mut x), Point::Zoned(y)) => {
            let y = y.with_time_zone(x.time_zone().clone());
            if f != Func::DurationBetweenSeconds {
                months = months_between(x.datetime(), y.datetime())?;
            }
            if f == Func::DurationBetween {
                x = zoned_step(&x, months, 0)?;
                days = days_between(x.datetime(), y.datetime())?;
                x = zoned_step(&x, 0, days)?;
            }
            y.duration_since(&x)
        }
        (Point::Civil(mut x), Point::Civil(y)) => {
            if f != Func::DurationBetweenSeconds {
                months = months_between(x, y)?;
            }
            if f == Func::DurationBetween {
                x = civil_step(x, months, 0)?;
                days = days_between(x, y)?;
                x = civil_step(x, 0, days)?;
            }
            y.duration_since(x)
        }
        (Point::LocalClock(x), Point::LocalClock(y))
        | (Point::ZonedClock(x), Point::ZonedClock(y))
            if f != Func::DurationBetweenMonths =>
        {
            SignedDuration::from_nanos(y - x)
        }
        _ => return Err(incompatible()),
    };
    duration(if f == Func::DurationBetweenMonths {
        IsoDuration::new(months, 0, 0, 0)
    } else {
        IsoDuration::new(months, days, rest.as_secs(), rest.subsec_nanos().into())
    })
}

/// The date of `y`, one day nearer to the date of `x` when the time of day
/// of `y` does not reach that of `x`: the last day that a whole unit from
/// `x` may end on. This is the rule of `java.time`, whose BSD-licensed
/// source was studied (ThreeTen-Backport @ `01754f0`,
/// `LocalDateTime.until`); so is the comparison of the days in
/// [`months_between`] (`LocalDate.monthsUntil`).
fn reached_date(x: DateTime, y: DateTime) -> Result<Date, Error> {
    let nearer = if y.date() > x.date() && y.time() < x.time() {
        y.date().yesterday()
    } else if y.date() < x.date() && y.time() > x.time() {
        y.date().tomorrow()
    } else {
        Ok(y.date())
    };
    nearer.map_err(|_| datetime_overflow())
}

/// The whole months from `x` to `y`, negative if `y` is before `x`.
fn months_between(x: DateTime, y: DateTime) -> Result<i64, Error> {
    let (start, end) = (x.date(), reached_date(x, y)?);
    let index = |d: Date| i64::from(d.year()) * 12 + i64::from(d.month());
    let months = index(end) - index(start);
    Ok(if months > 0 && end.day() < start.day() {
        months - 1
    } else if months < 0 && end.day() > start.day() {
        months + 1
    } else {
        months
    })
}

/// The whole days from `x` to `y`, negative if `y` is before `x`.
fn days_between(x: DateTime, y: DateTime) -> Result<i64, Error> {
    Ok(reached_date(x, y)?.duration_since(x.date()).as_hours() / 24)
}

/// Temporal arithmetic: an instant `±` a duration and a duration `+` an
/// instant ([`shift`]); a duration `±` a duration, by component; a
/// duration `*` a number and a number `*` a duration; a duration `/` a
/// number. A product by an integer is exact; a product by a float and a
/// quotient carry the fraction of each component to the smaller units
/// ([`IsoDuration::from_floats`]). Other operand types raise 22G03.
///
/// # Errors
///
/// As above; 22008 for an instant outside the supported range; 22015 for
/// a duration overflow, an infinite or NaN factor and a NaN divisor
/// included; 22012 for a zero divisor.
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
        (ArithOp::Add, V::Duration(x), V::Duration(y)) => duration(x.checked_add(**y)),
        (ArithOp::Sub, V::Duration(x), V::Duration(y)) => duration(x.checked_sub(**y)),
        (ArithOp::Mul, V::Duration(d), V::Int(k)) | (ArithOp::Mul, V::Int(k), V::Duration(d)) => {
            duration(d.checked_mul(*k))
        }
        (ArithOp::Mul, V::Duration(d), k @ (V::Float(_) | V::Numeric(_)))
        | (ArithOp::Mul, k @ (V::Float(_) | V::Numeric(_)), V::Duration(d)) => {
            let k = as_f64(k);
            duration(IsoDuration::from_floats(d.as_floats().map(|x| x * k)))
        }
        (ArithOp::Div, V::Duration(d), V::Int(_) | V::Float(_) | V::Numeric(_)) => {
            let k = as_f64(b);
            if k == 0.0 {
                return Err(super::expr::division_by_zero());
            }
            duration(IsoDuration::from_floats(d.as_floats().map(|x| x / k)))
        }
        (ArithOp::Add, V::Duration(d), _) if is_instant(b) => shift(b, d, false),
        (ArithOp::Add | ArithOp::Sub, _, V::Duration(d)) if is_instant(a) => {
            shift(a, d, op == ArithOp::Sub)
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

/// `dt` moved by `months`, then by `days`; a day past the end of the month
/// that the months lead to is its last one.
fn civil_step(dt: DateTime, months: i64, days: i64) -> Result<DateTime, Error> {
    Span::new()
        .try_months(months)
        .and_then(|m| dt.checked_add(m))
        .and_then(|x| Span::new().try_days(days).and_then(|d| x.checked_add(d)))
        .map_err(|_| datetime_overflow())
}

/// `z` moved by `months`, then by `days`, on the clocks of its zone. Each
/// step that is not zero ends at a time its zone has: a time that the zone
/// skips moves forward by what is skipped, and a time that it repeats
/// keeps the offset before the step if that is one of the two, else takes
/// the earlier. These are the rules of `java.time`, whose BSD-licensed
/// source was studied (ThreeTen-Backport @ `01754f0`,
/// `ZonedDateTime.ofLocal`).
fn zoned_step(z: &Zoned, months: i64, days: i64) -> Result<Zoned, Error> {
    let mut z = z.clone();
    for (months, days) in [(months, 0), (0, days)] {
        if (months, days) == (0, 0) {
            continue;
        }
        let dt = civil_step(z.datetime(), months, days)?;
        let there = z.time_zone().to_ambiguous_zoned(dt);
        z = match there.offset() {
            AmbiguousOffset::Fold { after, .. } if after == z.offset() => there.later(),
            _ => there.compatible(),
        }
        .map_err(|_| datetime_overflow())?;
    }
    Ok(z)
}

/// `instant ± duration` (rmp #451): the months, the days, then the seconds
/// and nanoseconds, each from the result before it.
///
/// - A date has no time of day: it takes the whole days of the seconds,
///   86 400 s each, and ignores what is left.
/// - A time has no date: it ignores the months and the days, and wraps at
///   24 hours.
/// - The months and days of a zoned date-time move its clock
///   ([`zoned_step`]); its seconds are elapsed ones.
fn shift(instant: &Value, d: &IsoDuration, minus: bool) -> Result<Value, Error> {
    let signed = |n: i64| {
        if minus {
            n.checked_neg().ok_or_else(interval_overflow)
        } else {
            Ok(n)
        }
    };
    let (months, days) = (signed(d.months())?, signed(d.days())?);
    let mut time = SignedDuration::new(d.seconds(), d.nanos() as i32);
    if minus {
        time = time.checked_neg().ok_or_else(interval_overflow)?;
    }
    Ok(match instant {
        Value::Date(date) => {
            let moved = civil_step(date.to_datetime(Time::midnight()), months, days)?;
            // Truncated before the sign of the operation applies.
            let whole = signed(d.seconds() / 86_400)?;
            Value::Date(civil_step(moved, 0, whole)?.date())
        }
        Value::LocalDateTime(dt) => Value::LocalDateTime(
            civil_step(*dt, months, days)?
                .checked_add(time)
                .map_err(|_| datetime_overflow())?,
        ),
        Value::LocalTime(t) => Value::LocalTime(t.wrapping_add(time)),
        Value::ZonedTime(z) => Value::ZonedTime(ZonedTime {
            time: z.time.wrapping_add(time),
            offset: z.offset,
        }),
        Value::ZonedDateTime(z) => {
            let mut out = (**z).clone();
            out.zoned = zoned_step(&z.zoned, months, days)?
                .checked_add(time)
                .map_err(|_| datetime_overflow())?;
            Value::ZonedDateTime(Box::new(out))
        }
        _ => return Err(super::expr::internal("a shift of a non-instant")),
    })
}

#[cfg(test)]
mod charge_tests;
#[cfg(test)]
mod tests;

/// `GRAPH x` and `TABLE x`: `x`, if it is of that type.
fn reference_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    match (f, &args[0]) {
        (Func::GraphRef, v @ Value::Graph(_)) | (Func::TableRef, v @ Value::Table(_)) => {
            Ok(v.clone())
        }
        (_, other) => Err(invalid_type(&format!(
            "{} of {}",
            row(f).name,
            type_name(other)
        ))),
    }
}

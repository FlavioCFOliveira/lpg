//! Declared types of the reference evaluator (rmp #594): their text, which
//! values belong to them (`IS TYPED`) and the conversions of `CAST`, written
//! from TS-21 ("Value type descriptors", "Conversions") with exact rationals.
//! It shares no code with `src/types/{cast,value_type}.rs`.

use num_bigint::BigInt;

use super::ast::quote_plain;
use super::value::{
    Eval, Fault, OVERFLOW, TYPE, decimal, from_ratio, integer, is_decimal, is_integer, ratio,
};
use crate::types::{Value, temporal};

/// A type without its nullability.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    Bool,
    /// The fewest and the most characters.
    Str(usize, Option<usize>),
    /// Whether it has a sign, and its width in bits.
    Int(bool, u32),
    /// `INT(p)`: the decimal digits.
    Digits(u32),
    /// The precision and the scale.
    Decimal(u32, u32),
    /// 16, 32 or 64 bits.
    Float(u32),
    Date,
    LocalTime,
    ZonedTime,
    LocalDateTime,
    ZonedDateTime,
    Duration,
    List(Box<Type>, Option<usize>),
    Record(Vec<(String, Type)>),
    /// In the order of precedence.
    Union(Vec<Type>),
    Node,
    Edge,
    Path,
    Any,
}

/// A declared type.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Type {
    pub(crate) kind: Kind,
    pub(crate) not_null: bool,
}

impl From<Kind> for Type {
    fn from(kind: Kind) -> Type {
        Type {
            kind,
            not_null: false,
        }
    }
}

impl Type {
    /// Whether a conversion to it may give a decimal or an integer beyond 64
    /// bits.
    #[cfg(feature = "bolt")]
    pub(crate) fn numeric(&self) -> bool {
        match &self.kind {
            Kind::Decimal(..) => true,
            Kind::Int(signed, bits) => *bits > 64 || *bits == 64 && !signed,
            Kind::List(t, _) => t.numeric(),
            Kind::Record(fs) => fs.iter().any(|(_, t)| t.numeric()),
            _ => false,
        }
    }

    /// The feature codes that it needs.
    pub(crate) fn features(&self, add: &mut dyn FnMut(&str)) {
        match &self.kind {
            Kind::Int(signed, bits) => add(match (signed, bits) {
                (false, 8) => "GV01",
                (true, 8) => "GV02",
                (false, 16) => "GV03",
                (true, 16) => "GV04",
                (false, 32) => "GV06",
                (true, 32) => "GV07",
                (false, 128) => "GV13",
                (true, 128) => "GV14",
                (false, 256) => "GV15",
                (true, 256) => "GV16",
                (false, _) => "GV11",
                (true, _) => "GV12",
            }),
            Kind::Digits(_) => add("GV09"),
            Kind::Decimal(..) => add("GV17"),
            Kind::Float(16) => add("GV20"),
            Kind::Float(32) => add("GV21"),
            Kind::Float(_) => add("GV24"),
            Kind::Str(0, None) => {}
            Kind::Str(..) => add("GV30"),
            Kind::List(t, max) => {
                add(if max.is_some() {
                    "GV50 maximum"
                } else {
                    "GV50"
                });
                t.features(add);
            }
            Kind::Record(fs) => {
                add("GV45");
                fs.iter().for_each(|(_, t)| t.features(add));
            }
            Kind::Union(ts) => {
                add("GV66");
                ts.iter().for_each(|t| t.features(add));
            }
            Kind::Path => add("GV55"),
            Kind::Any => add("GV65"),
            _ => {}
        }
        if self.not_null {
            add("GV90");
        }
    }

    /// Its GQL text.
    pub(crate) fn text(&self) -> String {
        let base = match &self.kind {
            Kind::Bool => "BOOL".to_owned(),
            Kind::Str(0, None) => "STRING".to_owned(),
            Kind::Str(0, Some(max)) => format!("STRING({max})"),
            Kind::Str(min, max) => format!("STRING({min}, {})", max.unwrap_or(1_000)),
            Kind::Int(true, bits) => format!("INT{bits}"),
            Kind::Int(false, bits) => format!("UINT{bits}"),
            Kind::Digits(p) => format!("INT({p})"),
            Kind::Decimal(p, s) => format!("DECIMAL({p}, {s})"),
            Kind::Float(bits) => format!("FLOAT{bits}"),
            Kind::Date => "DATE".to_owned(),
            Kind::LocalTime => "LOCAL TIME".to_owned(),
            Kind::ZonedTime => "ZONED TIME".to_owned(),
            Kind::LocalDateTime => "LOCAL DATETIME".to_owned(),
            Kind::ZonedDateTime => "ZONED DATETIME".to_owned(),
            Kind::Duration => "DURATION".to_owned(),
            Kind::List(t, max) => {
                let max = max.map_or(String::new(), |n| format!("[{n}]"));
                format!("LIST<{}>{max}", t.text())
            }
            Kind::Record(fs) => {
                let fields: Vec<String> = (fs.iter())
                    .map(|(n, t)| format!("{} :: {}", quote_plain(n), t.text()))
                    .collect();
                format!("RECORD {{{}}}", fields.join(", "))
            }
            Kind::Union(ts) => {
                let members: Vec<String> = ts.iter().map(Type::text).collect();
                return format!("ANY VALUE<{}>", members.join(" | "));
            }
            Kind::Node => "ANY NODE".to_owned(),
            Kind::Edge => "ANY EDGE".to_owned(),
            Kind::Path => "PATH".to_owned(),
            Kind::Any => "ANY VALUE".to_owned(),
        };
        if self.not_null {
            format!("{base} NOT NULL")
        } else {
            base
        }
    }

    /// Whether a value belongs to it.
    pub(crate) fn holds(&self, v: &Value) -> bool {
        if matches!(v, Value::Null) {
            return !self.not_null;
        }
        match (&self.kind, v) {
            (Kind::Any, _)
            | (Kind::Bool, Value::Bool(_))
            | (Kind::Date, Value::Date(_))
            | (Kind::LocalTime, Value::LocalTime(_))
            | (Kind::ZonedTime, Value::ZonedTime(_))
            | (Kind::LocalDateTime, Value::LocalDateTime(_))
            | (Kind::ZonedDateTime, Value::ZonedDateTime(_))
            | (Kind::Duration, Value::Duration(_))
            | (Kind::Node, Value::Node(_))
            | (Kind::Edge, Value::Edge(_))
            | (Kind::Path, Value::Path(_)) => true,
            (Kind::Str(min, max), Value::String(s)) => {
                let n = s.chars().count();
                *min <= n && max.is_none_or(|m| n <= m)
            }
            (Kind::Int(..) | Kind::Digits(_), v) if is_integer(v) => self.in_range(v),
            (Kind::Decimal(p, s), v) if is_integer(v) || is_decimal(v) => {
                // The value at the scale of the type has no other digit, and
                // at most the digits of the precision.
                let Some((n, d)) = ratio(v) else { return false };
                let scaled = n * power(*s);
                (&scaled % &d) == BigInt::ZERO && digits(&(scaled / d)) <= *p as usize
            }
            (Kind::Float(bits), Value::Float(f)) => fits(*f, *bits),
            (Kind::List(t, max), Value::List(l)) => {
                max.is_none_or(|m| l.len() <= m) && l.iter().all(|x| t.holds(x))
            }
            (Kind::Record(fs), Value::Record(r)) => {
                fs.len() == r.len()
                    && r.iter()
                        .all(|(n, x)| fs.iter().any(|(m, t)| **m == **n && t.holds(x)))
            }
            (Kind::Union(ts), v) => ts.iter().any(|t| t.holds(v)),
            _ => false,
        }
    }

    /// Whether the integer `v` is in the range of this integer type.
    fn in_range(&self, v: &Value) -> bool {
        let Some((n, _)) = ratio(v) else { return false };
        let two = |bits: u32| BigInt::from(1) << bits;
        match self.kind {
            Kind::Int(true, bits) => -two(bits - 1) <= n && n < two(bits - 1),
            Kind::Int(false, bits) => BigInt::ZERO <= n && n < two(bits),
            Kind::Digits(p) => digits(&n) <= p as usize,
            _ => false,
        }
    }

    /// `CAST(v AS self)`.
    pub(crate) fn cast(&self, v: &Value) -> Eval<Value> {
        if matches!(v, Value::Null) {
            return match self.not_null {
                true => Err(Fault::Code("22004")),
                false => Ok(Value::Null),
            };
        }
        let scales = matches!(self.kind, Kind::Decimal(..));
        match (&self.kind, v) {
            // The elements of these may still change their scale.
            (Kind::List(t, max), Value::List(l)) => {
                if max.is_some_and(|m| l.len() > m) {
                    return Err(Fault::Code("22G0B"));
                }
                let mut out = Vec::new();
                for x in l.iter() {
                    out.push(t.cast(x).map_err(|e| within(e, "22G0C"))?);
                }
                return Ok(Value::List(out.into()));
            }
            (Kind::Record(fs), Value::Record(r)) => {
                let mut out = Vec::new();
                for (n, t) in fs {
                    let Some((name, x)) = r.iter().find(|(m, _)| **m == **n) else {
                        return Err(Fault::Code("22G0Y"));
                    };
                    let x = t.cast(x).map_err(|e| within(e, "22G0X"))?;
                    out.push((name.clone(), x));
                }
                return Ok(Value::Record(out.into()));
            }
            _ if !scales && self.holds(v) => return Ok(v.clone()),
            _ => {}
        }
        match (&self.kind, v) {
            (Kind::Bool, Value::String(s)) => match s.trim_matches(' ').to_lowercase().as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                _ => Err(Fault::Code("22018")),
            },
            (Kind::Int(..) | Kind::Digits(_), v) => {
                let (n, d) = number(v)?;
                let n = integer(n / d).ok_or(OVERFLOW)?;
                if self.in_range(&n) {
                    Ok(n)
                } else {
                    Err(OVERFLOW)
                }
            }
            (Kind::Decimal(p, s), v) => {
                let (n, d) = match v {
                    // Through its shortest text: 0.1 is 0.1.
                    Value::Float(f) if f.is_finite() => {
                        written(&format!("{f:e}")).expect("the digits of a float")
                    }
                    v => number(v)?,
                };
                let n = nearest(&(n * power(*s)), &d);
                match decimal(&n, *s) {
                    Some(v) if digits(&n) <= *p as usize => Ok(v),
                    _ => Err(OVERFLOW),
                }
            }
            (Kind::Float(64), v) => {
                if let Value::Float(_) = v {
                    return Ok(v.clone());
                }
                let (n, d) = number(v)?;
                let f = from_ratio(&n, &d);
                if f.is_finite() {
                    Ok(Value::Float(f))
                } else {
                    Err(OVERFLOW)
                }
            }
            (Kind::Float(32), v) => match v {
                Value::Float(f) if !f.is_finite() => Ok(v.clone()),
                // Rust's conversion rounds a FLOAT64 once; another number
                // would be rounded twice through one.
                Value::Float(f) if (*f as f32).is_finite() => {
                    Ok(Value::Float(f64::from(*f as f32)))
                }
                Value::Float(_) => Err(OVERFLOW),
                _ => Err(Fault::Skip("a FLOAT32 of another number")),
            },
            (Kind::Float(_), _) => Err(Fault::Skip("a FLOAT16")),
            (Kind::Str(min, max), v) => {
                let text = match v {
                    Value::String(s) => s.to_string(),
                    Value::Bool(true) => "TRUE".to_owned(),
                    Value::Bool(false) => "FALSE".to_owned(),
                    v if is_integer(v) => ratio(v).ok_or(TYPE)?.0.to_string(),
                    v if is_decimal(v) => super::value::digits(v).ok_or(TYPE)?,
                    Value::Date(_) | Value::LocalTime(_) | Value::LocalDateTime(_) => {
                        temporal::format(v).ok_or(TYPE)?
                    }
                    Value::Float(_)
                    | Value::ZonedTime(_)
                    | Value::ZonedDateTime(_)
                    | Value::Duration(_) => {
                        return Err(Fault::Skip("the text of a float, a zone or a duration"));
                    }
                    _ => return Err(TYPE),
                };
                let cs: Vec<char> = text.chars().collect();
                if let Some(max) = max.filter(|m| cs.len() > *m) {
                    if cs[max..].iter().any(|c| *c != ' ') {
                        return Err(Fault::Code("22001"));
                    }
                    return Ok(Value::string(&cs[..max].iter().collect::<String>()));
                }
                let pad = " ".repeat(min.saturating_sub(cs.len()));
                Ok(Value::string(&(text + &pad)))
            }
            (Kind::Date, Value::LocalDateTime(t)) => Ok(Value::Date(t.date())),
            (Kind::LocalTime, Value::LocalDateTime(t)) => Ok(Value::LocalTime(t.time())),
            (Kind::LocalDateTime, Value::Date(d)) => Ok(Value::LocalDateTime(
                jiff::civil::DateTime::from_parts(*d, jiff::civil::Time::midnight()),
            )),
            (Kind::Date, Value::ZonedDateTime(z)) => Ok(Value::Date(z.zoned().date())),
            (Kind::LocalTime, Value::ZonedDateTime(z)) => Ok(Value::LocalTime(z.zoned().time())),
            (Kind::LocalDateTime, Value::ZonedDateTime(z)) => {
                Ok(Value::LocalDateTime(z.zoned().datetime()))
            }
            (Kind::LocalTime, Value::ZonedTime(t)) => Ok(Value::LocalTime(t.time())),
            (
                Kind::Date
                | Kind::LocalTime
                | Kind::ZonedTime
                | Kind::LocalDateTime
                | Kind::ZonedDateTime
                | Kind::Duration,
                Value::String(_),
            ) => Err(Fault::Skip("a temporal value of a text")),
            (
                Kind::ZonedTime,
                Value::LocalTime(_) | Value::LocalDateTime(_) | Value::ZonedDateTime(_),
            )
            | (Kind::ZonedDateTime, Value::Date(_) | Value::LocalDateTime(_)) => {
                Err(Fault::Skip("the time zone of the session"))
            }
            (Kind::Union(ts), v) => {
                let scales = |t: &&Type| matches!(t.kind, Kind::Decimal(..)) && t.holds(v);
                if let Some(t) = ts.iter().find(scales) {
                    return t.cast(v);
                }
                if self.holds(v) {
                    return Ok(v.clone());
                }
                for t in ts {
                    match t.cast(v) {
                        Err(Fault::Code(_)) => {}
                        done => return done,
                    }
                }
                Err(TYPE)
            }
            (Kind::Node | Kind::Edge, v) => Err(Fault::Code(match v {
                Value::Node(_) | Value::Edge(_) => "22G0V",
                _ => "22G03",
            })),
            _ => Err(TYPE),
        }
    }
}

/// The error of a part as that of the whole.
fn within(e: Fault, code: &'static str) -> Fault {
    match e {
        Fault::Code(_) => Fault::Code(code),
        skip => skip,
    }
}

fn power(n: u32) -> BigInt {
    BigInt::from(10).pow(n)
}

/// The number of decimal digits of `n`; one for zero.
fn digits(n: &BigInt) -> usize {
    n.magnitude().to_string().len()
}

/// `n / d` rounded half away from zero, for `d > 0`.
pub(super) fn nearest(n: &BigInt, d: &BigInt) -> BigInt {
    let half = if *n < BigInt::ZERO { -d } else { d.clone() };
    // BigInt division truncates toward zero.
    (n * 2 + half) / (d * 2)
}

/// The exact value of a number or of the text of one.
fn number(v: &Value) -> Eval<(BigInt, BigInt)> {
    match v {
        Value::String(s) => written(s.trim_matches(' ')).ok_or(Fault::Code("22018")),
        Value::Float(f) if !f.is_finite() => Err(OVERFLOW),
        v => ratio(v).ok_or(TYPE),
    }
}

/// The number that `[+-]digits[.digits][e[+-]digits]` writes.
fn written(s: &str) -> Option<(BigInt, BigInt)> {
    let (sign, rest) = match s.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, s.strip_prefix('+').unwrap_or(s)),
    };
    let (body, exp) = match rest.split_once(['e', 'E']) {
        Some((b, e)) => (b, e.parse::<i32>().ok()?),
        None => (rest, 0),
    };
    let (whole, part) = body.split_once('.').unwrap_or((body, ""));
    let all = format!("{whole}{part}");
    if all.is_empty() || !all.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = BigInt::parse_bytes(all.as_bytes(), 10)? * sign;
    let exp = exp - part.len() as i32;
    Some(if exp < 0 {
        (n, power(exp.unsigned_abs()))
    } else {
        (n * power(exp.unsigned_abs()), 1.into())
    })
}

/// Whether a binary format of 16 or 32 bits holds `f` exactly.
fn fits(f: f64, bits: u32) -> bool {
    if !f.is_finite() || f == 0.0 || bits == 64 {
        return true;
    }
    if bits == 32 {
        return f64::from(f as f32) == f;
    }
    // IEEE 754 binary16: 11 significant bits, a least step of 2^-24 and a
    // greatest value of 65504.
    let steps = f.abs() * f64::from(1 << 24);
    let mut least = 1.0;
    while steps / least >= 2048.0 {
        least *= 2.0;
    }
    f.abs() <= 65504.0 && (steps / least).fract() == 0.0
}

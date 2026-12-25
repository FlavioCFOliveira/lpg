//! The numeric functions (GF01), the trigonometric functions (GF02) and the
//! logarithmic functions (GF03).
//!
//! * `ABS`, `FLOOR`, `CEIL` and `MOD` keep the type of an argument: an
//!   integer, a decimal or a float.
//! * `SQRT` of a FLOAT128 or a FLOAT256 has its type. Every other function
//!   returns a FLOAT64 (ID069; Neo4j returns `FLOAT`), computed from the
//!   nearest FLOAT64 of each argument with Rust's `std`. An argument that
//!   FLOAT64 cannot represent, even approximately, raises 22003, except in a
//!   logarithm, which reads its exponent apart.
//! * An infinite or NaN result follows IEEE 754 (GA01), except where the
//!   standard names a condition: 2201E for a logarithm of a number that is
//!   not above zero or of a base that is not above zero or is one; 2201F for
//!   zero to a negative power, a negative number to a power that is not
//!   whole, and the square root of a negative number, which ISO 20.22
//!   defines as a power; 22012 for an exact `MOD` by zero.
//!
//! Ported from zu @ `a821319` (<https://github.com/tamnd/zu>, Apache-2.0,
//! see `LICENSE-APACHE`), `crates/zu-query/src/functions.rs` (`real_kernel`,
//! `pair_kernel`, `exact_kernel`). Adapted: lpg's wide numbers, IEEE 754
//! results, messages without the argument (FR-OBS-002), logarithms of base
//! 2 and 10 by their own functions.

use super::{Clock, Func, duration, row};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::expr::{division_by_zero, internal, invalid_type, out_of_range, type_name};
use crate::types::Value;
use crate::types::numeric::{self, Num, Whole};

/// A numeric function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Math {
    Floor,
    Ceil,
    Mod,
    Sqrt,
    Power,
    Exp,
    Ln,
    Log10,
    /// `LOG(base, x)`.
    Log,
    Sin,
    Cos,
    Tan,
    Cot,
    Sinh,
    Cosh,
    Tanh,
    Asin,
    Acos,
    Atan,
    Degrees,
    Radians,
}

fn bad_logarithm(f: Func, what: &str) -> Error {
    Error::new(
        codes::C2201E,
        format!(
            "invalid argument for natural logarithm: {} of {what}",
            row(f).name
        ),
    )
}

fn bad_power(what: &str) -> Error {
    Error::new(
        codes::C2201F,
        format!("invalid argument for power function: {what}"),
    )
}

/// The argument `v` of `f` as a FLOAT64.
///
/// # Errors
///
/// 22G03 for a value that is not a number; 22003 for a number that is not
/// zero and becomes one, or becomes infinite.
fn real(f: Func, v: &Value) -> Result<f64, Error> {
    let x = number(f, v)?;
    if matches!(v, Value::Numeric(n) if n.is_float()) && (x == 0.0 || x.is_infinite()) {
        return Err(out_of_range(&format!(
            "an argument of {} beyond the exponents of FLOAT64",
            row(f).name
        )));
    }
    Ok(x)
}

fn number(f: Func, v: &Value) -> Result<f64, Error> {
    v.number()
        .ok_or_else(|| invalid_type(&format!("{} of {}", row(f).name, type_name(v))))
}

/// The binary logarithm's two parts of an argument that is above zero: a
/// FLOAT64 and a power of two, 0 except for a number beyond the exponents of
/// FLOAT64.
fn positive(f: Func, v: &Value) -> Result<(f64, f64), Error> {
    number(f, v)?;
    let (x, power) = match v {
        Value::Numeric(n) => match &n.0 {
            Num::Float(w) => w.split(),
            _ => (n.to_f64(), 0),
        },
        v => (number(f, v)?, 0),
    };
    if x <= 0.0 {
        return Err(bad_logarithm(f, "a number that is not above zero"));
    }
    Ok((x, power as f64))
}

/// The functions of one argument.
pub(super) fn real_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    use std::f64::consts::{LN_2, LOG10_2};
    let Func::Math(math) = f else {
        return Err(internal("a numeric kernel for another function"));
    };
    let v = &args[0];
    let answer = match math {
        Math::Ln => {
            let (x, power) = positive(f, v)?;
            x.ln() + power * LN_2
        }
        Math::Log10 => {
            let (x, power) = positive(f, v)?;
            x.log10() + power * LOG10_2
        }
        Math::Sqrt => {
            if number(f, v)? < 0.0 || numeric::is_negative(v) {
                return Err(bad_power("the square root of a negative number"));
            }
            return Ok(numeric::sqrt(v));
        }
        Math::Exp => real(f, v)?.exp(),
        Math::Sin => real(f, v)?.sin(),
        Math::Cos => real(f, v)?.cos(),
        Math::Tan => real(f, v)?.tan(),
        Math::Cot => {
            let x = real(f, v)?;
            x.cos() / x.sin()
        }
        Math::Sinh => real(f, v)?.sinh(),
        Math::Cosh => real(f, v)?.cosh(),
        Math::Tanh => real(f, v)?.tanh(),
        // NaN outside -1 to 1, as in Neo4j.
        Math::Asin => real(f, v)?.asin(),
        Math::Acos => real(f, v)?.acos(),
        Math::Atan => real(f, v)?.atan(),
        Math::Degrees => real(f, v)?.to_degrees(),
        Math::Radians => real(f, v)?.to_radians(),
        Math::Floor | Math::Ceil | Math::Mod | Math::Power | Math::Log => {
            return Err(internal("a numeric kernel for another function"));
        }
    };
    Ok(Value::Float(answer))
}

/// `MOD(a, b)`, `POWER(x, y)` and `LOG(base, x)`.
pub(super) fn pair_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    let (a, b) = (&args[0], &args[1]);
    let answer = match f {
        Func::Math(Math::Mod) => {
            number(f, a)?;
            number(f, b)?;
            return numeric::remainder(a, b).ok_or_else(division_by_zero);
        }
        Func::Math(Math::Power) => {
            let (x, y) = (real(f, a)?, real(f, b)?);
            if x == 0.0 && y < 0.0 {
                return Err(bad_power("zero to a negative power"));
            }
            if x < 0.0 && y.is_finite() && y.fract() != 0.0 {
                return Err(bad_power("a negative number to a power that is not whole"));
            }
            x.powf(y)
        }
        Func::Math(Math::Log) => {
            let (base, p) = positive(f, a)?;
            if base == 1.0 && p == 0.0 {
                return Err(bad_logarithm(f, "the base 1"));
            }
            let (x, q) = positive(f, b)?;
            if p == 0.0 && base == 2.0 {
                x.log2() + q
            } else if p == 0.0 && q == 0.0 && base == 10.0 {
                x.log10()
            } else {
                (x.ln() + q * std::f64::consts::LN_2) / (base.ln() + p * std::f64::consts::LN_2)
            }
        }
        _ => return Err(internal("a numeric kernel for another function")),
    };
    Ok(Value::Float(answer))
}

/// `ABS`, `FLOOR` and `CEIL`. `ABS` of a duration (GV41) is the duration,
/// every component negated when its average length is below zero.
pub(super) fn exact_kernel(f: Func, args: &[Value], _: &Clock<'_>) -> Result<Value, Error> {
    let v = &args[0];
    if let (Func::Abs, Value::Duration(d)) = (f, v) {
        return duration(d.checked_abs());
    }
    number(f, v)?;
    match f {
        Func::Abs => match v {
            Value::Float(x) => Ok(Value::Float(x.abs())),
            v if numeric::is_negative(v) => crate::query::expr::negate(v),
            v => Ok(v.clone()),
        },
        Func::Math(Math::Floor) => Ok(numeric::whole(v, Whole::Floor)),
        Func::Math(Math::Ceil) => Ok(numeric::whole(v, Whole::Ceil)),
        _ => Err(internal("a numeric kernel for another function")),
    }
}

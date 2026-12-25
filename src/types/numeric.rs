//! Numbers beyond INT64 and FLOAT64 (GV11, GV13 to GV17, GV20 to GV26).
//!
//! A [`Numeric`] is an integer of up to 256 bits, an exact [`Decimal`] or a
//! binary floating point number that FLOAT64 does not hold.
//!
//! **Canonical form.** An integer that INT64 holds is [`Value::Int`], and a
//! float that FLOAT64 holds exactly, a zero, an infinity and NaN are
//! [`Value::Float`]; a decimal is always a [`Numeric`]. A value therefore
//! carries no width: whether it belongs to a type is a question of range
//! (`src/types/value_type.rs`), and the operations take the narrowest type
//! that holds it. [`int`], [`wide`] and [`rounded`] give this form.
//!
//! **Arithmetic** ([`arith`]):
//! * two integers: exact; 22003 when the result is no value of INT256 or
//!   UINT256. Two INT64 values never come here;
//! * a decimal and an exact number: a decimal. The sum has the larger scale,
//!   the product the sum of the scales, the quotient the larger scale plus 6
//!   digits, rounded half away from zero; 22003 above 38 digits;
//! * a float and any number: the other number is converted to the wider
//!   format of the two, and the result is rounded to it, ties to even. The
//!   formats are FLOAT64, FLOAT128 and FLOAT256; infinities, NaN and zeros
//!   follow IEEE 754.
//!
//! The one exact comparison across numeric types ([`cmp`]) follows selene-db
//! @ `19b39d1` (<https://github.com/jscott3201/selene-db>, MIT OR
//! Apache-2.0) `crates/selene-core/src/numeric_value.rs`, studied: every
//! number is an exact rational. Adapted to big integers and wide floats.

use std::cmp::Ordering;
use std::fmt;

use num_bigint::{BigInt, BigUint, Sign};

use super::decimal::{Decimal, MAX_DIGITS, div_round, pow10};
use super::wide_float::{Format, Rounded, WideFloat, round};
use super::{Value, lexical};
use crate::error::Error;
use crate::query::expr::{ArithOp, division_by_zero, out_of_range};

/// A number that is not a value of INT64 or FLOAT64 (module documentation).
#[derive(Debug, Clone, PartialEq)]
pub struct Numeric(pub(crate) Num);

/// What a [`Numeric`] holds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Num {
    /// An integer outside INT64, of INT256 or UINT256.
    Int(BigInt),
    /// A decimal.
    Decimal(Decimal),
    /// A float that FLOAT64 does not hold, of FLOAT256.
    Float(WideFloat),
}

/// The bytes a [`Numeric`] is charged: its box and the digits of the widest.
pub(crate) const BYTES: usize = 96;
const _: () = assert!(size_of::<Numeric>() + 32 <= BYTES);

impl Numeric {
    /// The nearest FLOAT64, ties to even; an infinity beyond its range.
    #[must_use]
    pub fn to_f64(&self) -> f64 {
        match &self.0 {
            Num::Int(n) => big_f64(n),
            Num::Decimal(d) => d.to_f64(),
            Num::Float(w) => w.to_f64(),
        }
    }

    /// The decimal, if the number is one.
    #[must_use]
    pub fn as_decimal(&self) -> Option<&Decimal> {
        match &self.0 {
            Num::Decimal(d) => Some(d),
            _ => None,
        }
    }

    /// Whether the number is an integer beyond INT64.
    #[must_use]
    pub fn is_integer(&self) -> bool {
        matches!(self.0, Num::Int(_))
    }

    /// Whether the number is a float that FLOAT64 does not hold.
    #[must_use]
    pub fn is_float(&self) -> bool {
        matches!(self.0, Num::Float(_))
    }
}

impl fmt::Display for Numeric {
    /// The digits of an integer, a decimal with its scale (`1.20`), and the
    /// shortest scientific form of a float (`1.5E400`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Num::Int(n) => write!(f, "{n}"),
            Num::Decimal(d) => write!(f, "{d}"),
            Num::Float(w) => write!(f, "{w}"),
        }
    }
}

/// An integer of any 128-bit value.
impl From<i128> for Value {
    fn from(n: i128) -> Value {
        int(n.into()).expect("INT256 holds every 128-bit integer")
    }
}

/// An integer of any 128-bit value.
impl From<u128> for Value {
    fn from(n: u128) -> Value {
        int(n.into()).expect("INT256 holds every 128-bit integer")
    }
}

/// The error of a [`Value`] that is not an integer of the wanted range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotAnInteger(());

impl fmt::Display for NotAnInteger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the value is not an integer of the range of the type")
    }
}

impl std::error::Error for NotAnInteger {}

/// The integer that `v` is: never a rounded decimal or float.
fn as_integer<T>(v: &Value) -> Result<T, NotAnInteger>
where
    T: TryFrom<i64> + for<'a> TryFrom<&'a BigInt>,
{
    let bad = NotAnInteger(());
    match v {
        Value::Int(i) => T::try_from(*i).map_err(|_| bad),
        Value::Numeric(n) => match &n.0 {
            Num::Int(n) => T::try_from(n).map_err(|_| bad),
            _ => Err(bad),
        },
        _ => Err(bad),
    }
}

impl TryFrom<&Value> for i128 {
    type Error = NotAnInteger;

    fn try_from(v: &Value) -> Result<i128, NotAnInteger> {
        as_integer(v)
    }
}

impl TryFrom<&Value> for u128 {
    type Error = NotAnInteger;

    fn try_from(v: &Value) -> Result<u128, NotAnInteger> {
        as_integer(v)
    }
}

impl Value {
    /// The integer that `digits` writes in base 10, after an optional sign,
    /// of up to 256 bits: a value of `INT256` or `UINT256`. `None` for other
    /// text and for a larger number.
    ///
    /// ```
    /// use lpg::Value;
    ///
    /// let wide = Value::integer("340282366920938463463374607431768211456");
    /// assert!(matches!(wide, Some(Value::Numeric(n)) if n.is_integer()));
    /// assert_eq!(Value::integer("7"), Some(Value::Int(7)));
    /// ```
    #[must_use]
    pub fn integer(digits: &str) -> Option<Value> {
        parse_int(digits)
    }

    /// The FLOAT128 nearest to the number that `text` writes, ties to even.
    /// `None` for other text and for a number beyond the type's range.
    #[must_use]
    pub fn float128(text: &str) -> Option<Value> {
        lexical::wide_float(text, Format::B128)
    }

    /// The FLOAT256 nearest to the number that `text` writes, as
    /// [`Value::float128`].
    #[must_use]
    pub fn float256(text: &str) -> Option<Value> {
        lexical::wide_float(text, Format::B256)
    }
}

impl From<Decimal> for Value {
    fn from(d: Decimal) -> Value {
        Value::Numeric(Box::new(Numeric(Num::Decimal(d))))
    }
}

/// Whether a list of a property may hold `a` and `b` together (IV011): two
/// values of one type, whatever the width of a number.
pub(crate) fn same_kind(a: &Value, b: &Value) -> bool {
    let kind = |v: &Value| match v {
        Value::Int(_) => Some(0),
        Value::Float(_) => Some(1),
        Value::Numeric(n) => Some(match n.0 {
            Num::Int(_) => 0,
            Num::Float(_) => 1,
            Num::Decimal(_) => 2,
        }),
        _ => None,
    };
    match (kind(a), kind(b)) {
        (None, None) => std::mem::discriminant(a) == std::mem::discriminant(b),
        (a, b) => a == b,
    }
}

/// The integer that `text` writes, an optional sign and decimal digits;
/// `None` for other text and for one that [`int`] refuses.
pub(crate) fn parse_int(text: &str) -> Option<Value> {
    if let Ok(i) = text.parse() {
        return Some(Value::Int(i));
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = digits.trim_start_matches('0');
    // UINT256 has 78 digits.
    if digits.len() > 78 {
        return None;
    }
    let n = BigInt::parse_bytes(digits.as_bytes(), 10)?;
    int(if text.starts_with('-') { -n } else { n })
}

/// The value of the integer `n`; `None` if neither INT256 nor UINT256 holds
/// it.
pub(crate) fn int(n: BigInt) -> Option<Value> {
    if let Ok(i) = i64::try_from(&n) {
        return Some(Value::Int(i));
    }
    let bits = n.magnitude().bits();
    let held = match n.sign() {
        // The minimum of INT256 has one bit more than the others.
        Sign::Minus => bits < 256 || bits == 256 && n.magnitude().trailing_zeros() == Some(255),
        _ => bits <= 256,
    };
    held.then(|| Value::Numeric(Box::new(Numeric(Num::Int(n)))))
}

/// The value of the float `w`.
pub(crate) fn wide(w: WideFloat) -> Value {
    if w.fits(Format::B64) {
        Value::Float(w.to_f64())
    } else {
        Value::Numeric(Box::new(Numeric(Num::Float(w))))
    }
}

/// The value of a rounded result, as IEEE 754 has it: a signed zero below
/// the format's range, an infinity above it.
pub(crate) fn rounded(r: Rounded) -> Value {
    let signed = |negative: bool, f: f64| Value::Float(if negative { -f } else { f });
    match r {
        Rounded::Zero(negative) => signed(negative, 0.0),
        Rounded::Overflow(negative) => signed(negative, f64::INFINITY),
        Rounded::Finite(w) => wide(w),
    }
}

/// The nearest FLOAT64 of `n`.
fn big_f64(n: &BigInt) -> f64 {
    WideFloat::exact(n.sign() == Sign::Minus, n.magnitude().clone(), 0).map_or(0.0, |w| w.to_f64())
}

/// An exact number: `n × 10^-scale`, and whether its type is DECIMAL.
#[derive(Debug, Clone)]
pub(crate) struct Exact {
    pub(crate) n: BigInt,
    pub(crate) scale: u16,
    pub(crate) decimal: bool,
}

impl Exact {
    /// The integer or decimal `v`; `None` for any other value.
    pub(crate) fn of(v: &Value) -> Option<Exact> {
        let (n, scale, decimal) = match v {
            Value::Int(i) => (BigInt::from(*i), 0, false),
            Value::Numeric(x) => match &x.0 {
                Num::Int(n) => (n.clone(), 0, false),
                Num::Decimal(d) => (BigInt::from(d.unscaled()), d.scale(), true),
                Num::Float(_) => return None,
            },
            _ => return None,
        };
        Some(Exact { n, scale, decimal })
    }

    /// The coefficient at `scale`, which is not below the number's own.
    fn at(&self, scale: u16) -> BigInt {
        if scale == self.scale {
            self.n.clone()
        } else {
            &self.n * pow10(u32::from(scale - self.scale))
        }
    }

    /// `self + other`, of any size.
    pub(crate) fn plus(&self, other: &Exact) -> Exact {
        let scale = self.scale.max(other.scale);
        Exact {
            n: self.at(scale) + other.at(scale),
            scale,
            decimal: self.decimal || other.decimal,
        }
    }

    /// The decimal at `scale`, rounded half away from zero (IA005); `None`
    /// above 38 digits.
    pub(crate) fn at_scale(&self, scale: u16) -> Option<Decimal> {
        if scale >= self.scale {
            Decimal::from_big(&self.at(scale), scale)
        } else {
            let by = pow10(u32::from(self.scale - scale));
            Decimal::from_big(&div_round(&self.n, &by), scale)
        }
    }

    /// The value; `None` if no exact type holds it.
    pub(crate) fn value(&self) -> Option<Value> {
        if self.decimal {
            Decimal::from_big(&self.n, self.scale).map(Value::from)
        } else {
            int(self.n.clone())
        }
    }

    /// The number divided by `count`, which is above 0: for a decimal, at
    /// its scale plus 6 digits, or at the largest scale that leaves it 38
    /// digits; for an integer, the nearest FLOAT64.
    pub(crate) fn mean(&self, count: i64) -> Option<Value> {
        let count = BigInt::from(count);
        if !self.decimal {
            let r = self.float(&count, Format::B64);
            return Some(rounded(r));
        }
        let top = (self.scale + 6).min(MAX_DIGITS);
        (0..=top).rev().find_map(|scale| {
            let (n, d) = if scale >= self.scale {
                (self.at(scale), count.clone())
            } else {
                (
                    self.n.clone(),
                    &count * pow10(u32::from(self.scale - scale)),
                )
            };
            Decimal::from_big(&div_round(&n, &d), scale).map(Value::from)
        })
    }

    /// The number divided by `by`, which is above 0, rounded to `format`.
    fn float(&self, by: &BigInt, format: Format) -> Rounded {
        let den = by.magnitude() * pow10(u32::from(self.scale)).magnitude();
        round(
            self.n.sign() == Sign::Minus,
            self.n.magnitude(),
            &den,
            0,
            format,
        )
    }

    /// The nearest number of `format`.
    pub(crate) fn rounded(&self, format: Format) -> Value {
        rounded(self.float(&BigInt::from(1), format))
    }

    /// The nearest FLOAT64.
    pub(crate) fn to_f64(&self) -> f64 {
        to_f64(&self.rounded(Format::B64))
    }
}

/// The coefficient and the scale of an exact number that an `i128` holds,
/// and whether it is a decimal: the operands of the quick paths.
fn small(v: &Value) -> Option<(i128, u16, bool)> {
    match v {
        Value::Int(i) => Some((i128::from(*i), 0, false)),
        Value::Numeric(x) => match &x.0 {
            Num::Decimal(d) => Some((d.unscaled(), d.scale(), true)),
            _ => None,
        },
        _ => None,
    }
}

/// `a op b` of a decimal and an exact number with an `i128` alone; `None`
/// when it needs more.
fn quick(op: ArithOp, a: &Value, b: &Value) -> Option<Decimal> {
    let ((x, s, p), (y, t, q)) = (small(a)?, small(b)?);
    if !p && !q {
        return None;
    }
    let up = |n: i128, by: u16| n.checked_mul(10i128.checked_pow(u32::from(by))?);
    let scale = s.max(t);
    match op {
        ArithOp::Add => Decimal::new(up(x, scale - s)?.checked_add(up(y, scale - t)?)?, scale),
        ArithOp::Sub => Decimal::new(up(x, scale - s)?.checked_sub(up(y, scale - t)?)?, scale),
        ArithOp::Mul => Decimal::new(x.checked_mul(y)?, s + t),
        ArithOp::Div => None,
    }
}

fn beyond_decimal() -> Error {
    out_of_range("a DECIMAL result of more than 38 digits")
}

fn beyond_integers() -> Error {
    out_of_range("an integer result of more than 256 bits")
}

/// `a op b` of two exact numbers.
fn exact(op: ArithOp, a: &Exact, b: &Exact) -> Result<Value, Error> {
    if op == ArithOp::Div && b.n.sign() == Sign::NoSign {
        return Err(division_by_zero());
    }
    if !a.decimal && !b.decimal {
        let n = match op {
            ArithOp::Add => &a.n + &b.n,
            ArithOp::Sub => &a.n - &b.n,
            ArithOp::Mul => &a.n * &b.n,
            // Truncated towards zero, as INT64 division is.
            ArithOp::Div => &a.n / &b.n,
        };
        return int(n).ok_or_else(beyond_integers);
    }
    let scale = a.scale.max(b.scale);
    let d = match op {
        ArithOp::Add => Decimal::from_big(&(a.at(scale) + b.at(scale)), scale),
        ArithOp::Sub => Decimal::from_big(&(a.at(scale) - b.at(scale)), scale),
        ArithOp::Mul => Decimal::from_big(&(&a.n * &b.n), a.scale + b.scale),
        ArithOp::Div => {
            let scale = (scale + 6).min(MAX_DIGITS);
            // a/b = (n / m) × 10^(sb − sa), and the coefficient of the
            // result is that number times 10^scale; scale is not below sa.
            let up = u32::from(scale) + u32::from(b.scale) - u32::from(a.scale);
            let mut n = &a.n * pow10(up);
            if b.n.sign() == Sign::Minus {
                n = -n;
            }
            Decimal::from_big(
                &div_round(&n, &BigInt::from(b.n.magnitude().clone())),
                scale,
            )
        }
    };
    d.map(Value::from).ok_or_else(beyond_decimal)
}

/// A float operand: a zero, an infinity or NaN, or a finite number.
pub(crate) enum Operand {
    Special(f64),
    Finite(WideFloat),
}

impl Operand {
    /// The number `v` as a float of `format`, which is not narrower than a
    /// float that `v` is.
    pub(crate) fn of(v: &Value, format: Format) -> Operand {
        if let Some(x) = Exact::of(v) {
            return match x.float(&BigInt::from(1), format) {
                Rounded::Zero(_) => Operand::Special(0.0),
                Rounded::Overflow(negative) => Operand::Special(if negative {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }),
                Rounded::Finite(w) => Operand::Finite(w),
            };
        }
        match v {
            Value::Float(f) => {
                WideFloat::from_f64(*f).map_or(Operand::Special(*f), Operand::Finite)
            }
            Value::Numeric(x) => match &x.0 {
                Num::Float(w) => Operand::Finite(w.clone()),
                _ => Operand::Special(f64::NAN),
            },
            _ => Operand::Special(f64::NAN),
        }
    }

    /// The number, or 1 with the sign of a finite one: a stand-in for an
    /// operation whose other operand is special.
    fn stand_in(&self) -> f64 {
        match self {
            Operand::Special(f) => *f,
            Operand::Finite(w) if w.is_negative() => -1.0,
            Operand::Finite(_) => 1.0,
        }
    }
}

/// `x op y` in FLOAT64, as IEEE 754 has it (GA01).
pub(crate) fn ieee(op: ArithOp, x: f64, y: f64) -> f64 {
    match op {
        ArithOp::Add => x + y,
        ArithOp::Sub => x - y,
        ArithOp::Mul => x * y,
        ArithOp::Div => x / y,
    }
}

/// `x op y` rounded to `format`, as IEEE 754 has it.
fn float(op: ArithOp, x: &Operand, y: &Operand, format: Format) -> Value {
    if let (Operand::Finite(a), Operand::Finite(b)) = (x, y) {
        return rounded(match op {
            ArithOp::Add => a.add(b, format),
            ArithOp::Sub => a.add(&b.negate(), format),
            ArithOp::Mul => a.mul(b, format),
            ArithOp::Div => a.div(b, format),
        });
    }
    // A zero does not change a sum.
    match (op, x, y) {
        (ArithOp::Add | ArithOp::Sub, Operand::Finite(a), Operand::Special(f)) if *f == 0.0 => {
            return rounded(a.round(format));
        }
        (ArithOp::Add, Operand::Special(f), Operand::Finite(b)) if *f == 0.0 => {
            return rounded(b.round(format));
        }
        (ArithOp::Sub, Operand::Special(f), Operand::Finite(b)) if *f == 0.0 => {
            return rounded(b.negate().round(format));
        }
        _ => {}
    }
    // Any other result depends on the sign of the finite operand alone.
    Value::Float(ieee(op, x.stand_in(), y.stand_in()))
}

/// The format of the float `v`, the narrowest from FLOAT64 on; `None` for an
/// exact number.
pub(crate) fn format(v: &Value) -> Option<Format> {
    match v {
        Value::Float(_) => Some(Format::B64),
        Value::Numeric(x) => match &x.0 {
            Num::Float(w) if w.fits(Format::B128) => Some(Format::B128),
            Num::Float(_) => Some(Format::B256),
            _ => None,
        },
        _ => None,
    }
}

/// `a op b` of two numbers, one of them a float, in `format` or in the
/// wider format of an operand.
pub(crate) fn float_arith(op: ArithOp, a: &Value, b: &Value, least: Format) -> Value {
    let format = [format(a), format(b)]
        .into_iter()
        .flatten()
        .fold(least, Format::max);
    if format == Format::B64 {
        return Value::Float(ieee(op, to_f64(a), to_f64(b)));
    }
    float(op, &Operand::of(a, format), &Operand::of(b, format), format)
}

/// `a op b` of two numbers that are not both INT64 (module documentation).
///
/// # Errors
///
/// 22003 for an exact result that no type holds; 22012 for an exact division
/// by zero.
pub(crate) fn arith(op: ArithOp, a: &Value, b: &Value) -> Result<Value, Error> {
    if let Some(d) = quick(op, a, b) {
        return Ok(d.into());
    }
    match (Exact::of(a), Exact::of(b)) {
        (Some(x), Some(y)) => exact(op, &x, &y),
        _ => Ok(float_arith(op, a, b, Format::B64)),
    }
}

/// The nearest FLOAT64 of the number `v`; NaN for any other value.
pub(crate) fn to_f64(v: &Value) -> f64 {
    match v {
        Value::Int(i) => *i as f64,
        Value::Float(f) => *f,
        Value::Numeric(n) => n.to_f64(),
        _ => f64::NAN,
    }
}

/// `-n`.
///
/// # Errors
///
/// 22003 for an integer below INT256.
pub(crate) fn negate(n: &Numeric) -> Result<Value, Error> {
    match &n.0 {
        Num::Int(n) => int(-n).ok_or_else(beyond_integers),
        Num::Decimal(d) => Ok(d.negate().into()),
        Num::Float(w) => Ok(wide(w.negate())),
    }
}

/// The sign of `n`.
fn sign(n: &BigInt) -> Ordering {
    n.sign().cmp(&Sign::NoSign)
}

/// Compares an exact number with a finite one other than zero.
fn exact_cmp(x: &Exact, w: &WideFloat) -> Ordering {
    let of_float = if w.is_negative() {
        Ordering::Less
    } else {
        Ordering::Greater
    };
    if sign(&x.n) != of_float {
        return sign(&x.n).cmp(&of_float);
    }
    // An exact number other than zero is from 10^-38 to 2^256: a float
    // outside that range needs no big numbers.
    let magnitude = if w.top() > 256 {
        Ordering::Less
    } else if w.top() < -128 {
        Ordering::Greater
    } else {
        let mut a = x.n.magnitude().clone();
        let mut b = w.sig() * pow10(u32::from(x.scale)).magnitude();
        if w.exp() < 0 {
            a <<= w.exp().unsigned_abs();
        } else {
            b <<= w.exp().unsigned_abs();
        }
        a.cmp(&b)
    };
    if w.is_negative() {
        magnitude.reverse()
    } else {
        magnitude
    }
}

/// Compares two numbers by exact value, one of them at least a [`Numeric`]:
/// NaN is above every number, and the zeros are equal.
pub(crate) fn cmp(a: &Value, b: &Value) -> Ordering {
    // Two decimals, or a decimal and an INT64, seldom need a big integer.
    if let (Some((x, s, _)), Some((y, t, _))) = (small(a), small(b))
        && let (Some(x), Some(y)) = (Decimal::new(x, s), Decimal::new(y, t))
    {
        return x.cmp(&y);
    }
    match (Exact::of(a), Exact::of(b)) {
        (Some(x), Some(y)) => {
            let scale = x.scale.max(y.scale);
            x.at(scale).cmp(&y.at(scale))
        }
        (Some(x), None) => match Operand::of(b, Format::B256) {
            Operand::Finite(w) => exact_cmp(&x, &w),
            Operand::Special(f) if f == 0.0 => sign(&x.n),
            Operand::Special(f) if f == f64::NEG_INFINITY => Ordering::Greater,
            // Positive infinity or NaN.
            Operand::Special(_) => Ordering::Less,
        },
        (None, Some(_)) => cmp(b, a).reverse(),
        (None, None) => match (Operand::of(a, Format::B256), Operand::of(b, Format::B256)) {
            (Operand::Finite(x), Operand::Finite(y)) => x.order(&y),
            // A zero, an infinity or NaN beside a finite number.
            (x, y) => super::float_cmp(x.stand_in(), y.stand_in()),
        },
    }
}

/// The exact binary form of a number other than zero: whether it is
/// negative, the exponent of its leading bit, the bits from that one on, and
/// whether a bit is set after them. The index key is made of it.
pub(crate) struct Binary {
    pub(crate) negative: bool,
    pub(crate) top: i64,
    pub(crate) bits: BigUint,
    pub(crate) more: bool,
}

/// The binary form of `n`, with at least `bits` bits when it has no finite
/// one; `None` for zero.
pub(crate) fn binary(n: &Numeric, bits: u64) -> Option<Binary> {
    let whole = |negative: bool, sig: &BigUint, exp: i64| Binary {
        negative,
        top: sig.bits() as i64 - 1 + exp,
        bits: sig.clone(),
        more: false,
    };
    Some(match &n.0 {
        Num::Int(n) => whole(n.sign() == Sign::Minus, n.magnitude(), 0),
        Num::Float(w) => whole(w.is_negative(), w.sig(), w.exp()),
        Num::Decimal(d) => {
            if d.is_zero() {
                return None;
            }
            // u × 10^-s = (u × 2^up / 5^s) × 2^-(s + up).
            let den = BigUint::from(5u8).pow(u32::from(d.scale()));
            let up = bits + den.bits() + 1;
            let n = BigUint::from(d.unscaled().unsigned_abs()) << up;
            let q = &n / &den;
            Binary {
                negative: d.unscaled() < 0,
                top: q.bits() as i64 - 1 - up as i64 - i64::from(d.scale()),
                more: &q * &den != n,
                bits: q,
            }
        }
    })
}

/// Whether the number `v` is below zero.
pub(crate) fn is_negative(v: &Value) -> bool {
    match v {
        Value::Int(i) => *i < 0,
        Value::Float(f) => *f < 0.0,
        Value::Numeric(n) => match &n.0 {
            Num::Int(n) => n.sign() == Sign::Minus,
            Num::Decimal(d) => d.unscaled() < 0,
            Num::Float(w) => w.is_negative(),
        },
        _ => false,
    }
}

/// A rounding to a whole number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Whole {
    /// The largest not above.
    Floor,
    /// The smallest not below.
    Ceil,
}

/// The number `v` rounded to a whole one of its type.
pub(crate) fn whole(v: &Value, to: Whole) -> Value {
    match v {
        Value::Float(f) => Value::Float(match to {
            Whole::Floor => f.floor(),
            Whole::Ceil => f.ceil(),
        }),
        Value::Numeric(n) => match &n.0 {
            Num::Decimal(d) => Value::from(match to {
                Whole::Floor => d.floor(),
                Whole::Ceil => d.ceil(),
            }),
            // An integer when its last bit is one of the units.
            Num::Float(w) if w.exp() < 0 => {
                let cut = w.sig() >> w.exp().unsigned_abs();
                // Away from zero for the floor of a negative number and the
                // ceiling of a positive one.
                let away = w.is_negative() == (to == Whole::Floor);
                let n = if away { cut + 1u8 } else { cut };
                WideFloat::exact(w.is_negative(), n, 0).map_or_else(
                    || Value::Float(if w.is_negative() { -0.0 } else { 0.0 }),
                    wide,
                )
            }
            _ => v.clone(),
        },
        v => v.clone(),
    }
}

/// The square root of `v`, a number not below zero: of a FLOAT128 or a
/// FLOAT256 in its format, of any other number a FLOAT64.
pub(crate) fn sqrt(v: &Value) -> Value {
    match v {
        Value::Numeric(n) => match (&n.0, format(v)) {
            (Num::Float(w), Some(format)) => rounded(w.sqrt(format)),
            _ => Value::Float(n.to_f64().sqrt()),
        },
        v => Value::Float(to_f64(v).sqrt()),
    }
}

/// The remainder of `a / b`, with the sign of `a`: exact, except that an
/// exact number beside a float is converted to its format first. `None` for
/// an exact division by zero.
pub(crate) fn remainder(a: &Value, b: &Value) -> Option<Value> {
    if let (Value::Int(x), Value::Int(y)) = (a, b) {
        // The remainder of the minimum by -1 is 0; its quotient overflows.
        return (*y != 0).then(|| Value::Int(x.wrapping_rem(*y)));
    }
    if let (Some(x), Some(y)) = (Exact::of(a), Exact::of(b)) {
        if y.n.sign() == Sign::NoSign {
            return None;
        }
        let scale = x.scale.max(y.scale);
        let decimal = x.decimal || y.decimal;
        let n = x.at(scale) % y.at(scale);
        // Its magnitude is not above that of either operand, one of which
        // has this scale: it always is a value.
        return Exact { n, scale, decimal }.value();
    }
    let format = [format(a), format(b)]
        .into_iter()
        .flatten()
        .fold(Format::B64, Format::max);
    if format == Format::B64 {
        return Some(Value::Float(to_f64(a) % to_f64(b)));
    }
    let (x, y) = (Operand::of(a, format), Operand::of(b, format));
    Some(match (&x, &y) {
        (Operand::Finite(p), Operand::Finite(q)) => p
            .rem(q)
            .map_or(Value::Float(if p.is_negative() { -0.0 } else { 0.0 }), wide),
        // The remainder by an infinity is the dividend.
        (Operand::Finite(p), Operand::Special(f)) if f.is_infinite() => wide(p.clone()),
        _ => Value::Float(x.stand_in() % y.stand_in()),
    })
}

/// The integer part of the finite number `v`; `None` for an infinity and
/// NaN, and for a number beyond 256 bits.
pub(crate) fn truncate(v: &Value) -> Option<BigInt> {
    if let Some(x) = Exact::of(v) {
        return Some(x.n / pow10(u32::from(x.scale)));
    }
    match Operand::of(v, Format::B256) {
        Operand::Special(f) => (f == 0.0).then(BigInt::default),
        Operand::Finite(w) if w.top() > 256 => None,
        Operand::Finite(w) => {
            let by = w.exp().unsigned_abs();
            let n = if w.exp() < 0 {
                w.sig() >> by
            } else {
                w.sig() << by
            };
            Some(BigInt::from_biguint(
                if w.is_negative() {
                    Sign::Minus
                } else {
                    Sign::Plus
                },
                n,
            ))
        }
    }
}

/// The number `v` rounded to a float of `format`; `None` beyond its range.
pub(crate) fn to_format(v: &Value, format: Format) -> Option<Value> {
    let r = if let Some(x) = Exact::of(v) {
        x.float(&BigInt::from(1), format)
    } else {
        match Operand::of(v, Format::B256) {
            Operand::Special(f) => return Some(Value::Float(f)),
            Operand::Finite(w) => w.round(format),
        }
    };
    match r {
        Rounded::Overflow(_) => None,
        r => Some(rounded(r)),
    }
}

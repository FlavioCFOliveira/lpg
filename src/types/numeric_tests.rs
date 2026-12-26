//! Tests of the numbers beyond INT64 and FLOAT64 (rmp #560, #561, #564).
//!
//! The model of every law is exact arithmetic on `num-bigint` integers,
//! written here: a number is `n / d` with integers of any size. A rounded
//! result is not computed a second time; [`nearest`] checks what IEEE 754
//! says of it, that no other number of the format is nearer, and that a tie
//! has an even significand.

use std::cmp::Ordering;

use num_bigint::{BigInt, BigUint, Sign};
use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::numeric::{self, Num, Numeric};
use super::wide_float::{Format, WideFloat};
use super::{Decimal, Value, key, lexical, record, total_cmp};
use crate::query::expr::{ArithOp, arith};
use crate::test_support::r#gen::values::number;
use crate::test_support::lpg_test;

const OPS: [ArithOp; 4] = [ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div];

fn ten(n: u32) -> BigInt {
    BigInt::from(10).pow(n)
}

/// `n × 2^e` as a fraction.
fn dyadic(n: BigInt, e: i64) -> Fraction {
    let by = e.unsigned_abs();
    if e >= 0 {
        Fraction(n << by, 1.into())
    } else {
        Fraction(n, BigInt::from(1) << by)
    }
}

/// An exact number: a numerator and a denominator above zero.
#[derive(Debug, Clone)]
struct Fraction(BigInt, BigInt);

impl Fraction {
    fn cmp(&self, o: &Fraction) -> Ordering {
        (&self.0 * &o.1).cmp(&(&o.0 * &self.1))
    }

    fn op(&self, op: ArithOp, o: &Fraction) -> Fraction {
        match op {
            ArithOp::Add => Fraction(&self.0 * &o.1 + &o.0 * &self.1, &self.1 * &o.1),
            ArithOp::Sub => Fraction(&self.0 * &o.1 - &o.0 * &self.1, &self.1 * &o.1),
            ArithOp::Mul => Fraction(&self.0 * &o.0, &self.1 * &o.1),
            ArithOp::Div if o.0.sign() == Sign::Minus => Fraction(-&self.0 * &o.1, -&o.0 * &self.1),
            ArithOp::Div => Fraction(&self.0 * &o.1, &o.0 * &self.1),
        }
    }

    fn abs(&self) -> Fraction {
        Fraction(self.0.magnitude().clone().into(), self.1.clone())
    }

    fn is_negative(&self) -> bool {
        self.0.sign() == Sign::Minus
    }
}

/// The exact number that `v` holds; `None` for an infinity and NaN.
fn exact(v: &Value) -> Option<Fraction> {
    Some(match v {
        Value::Int(i) => Fraction((*i).into(), 1.into()),
        Value::Float(f) if f.is_finite() => {
            // Read from the bits, not by `WideFloat::from_f64`.
            let bits = f.to_bits();
            let field = (bits >> 52 & 0x7FF) as i64;
            let low = bits & ((1 << 52) - 1);
            let n = if field == 0 { low } else { low | 1 << 52 };
            let n = BigInt::from(n);
            dyadic(
                if f.is_sign_negative() { -n } else { n },
                field.max(1) - 1075,
            )
        }
        Value::Numeric(n) => match &n.0 {
            Num::Int(n) => Fraction(n.clone(), 1.into()),
            Num::Decimal(d) => Fraction(d.unscaled().into(), ten(d.scale().into())),
            Num::Float(w) => {
                let n = BigInt::from(w.sig().clone());
                dyadic(if w.is_negative() { -n } else { n }, w.exp())
            }
        },
        _ => return None,
    })
}

/// The bits of the significand, the largest exponent of a leading bit and
/// the exponent of the last bit of a subnormal number (IEEE 754-2019,
/// table 3.5).
fn parameters(f: Format) -> (i64, i64, i64) {
    let (p, emax) = match f {
        Format::B16 => (11, 15),
        Format::B32 => (24, 127),
        Format::B64 => (53, 1023),
        Format::B128 => (113, 16_383),
        Format::B256 => (237, 262_143),
    };
    (p, emax, 2 - emax - p)
}

/// Checks that `got` is the number of `format` nearest to the magnitude that
/// `at` compares with a number (`Less`: it is below), ties to even.
fn nearest(got: &Value, format: Format, at: &dyn Fn(&Fraction) -> Ordering, what: &str) {
    let (p, emax, least) = parameters(format);
    let one = BigInt::from(1);
    if let Value::Float(f) = got {
        if f.is_infinite() {
            // Half a unit above the largest number, whose significand is odd.
            let limit = dyadic((&one << (p + 1)) - 1, emax - p);
            assert!(at(&limit).is_ge(), "{what}: an infinity");
            return;
        }
        if *f == 0.0 {
            assert!(at(&dyadic(one, least - 1)).is_le(), "{what}: a zero");
            return;
        }
        assert!(!f.is_nan(), "{what}: NaN");
    }
    // The magnitude as an odd number and an exponent.
    let Fraction(n, d) = exact(got).unwrap().abs();
    let (n, d) = (n.magnitude().clone(), d.magnitude().clone());
    let zeros = n.trailing_zeros().unwrap();
    let (sig, exp) = (
        &n >> zeros,
        zeros as i64 - d.trailing_zeros().unwrap() as i64,
    );
    let top = exp + sig.bits() as i64 - 1;
    assert!(
        sig.bits() as i64 <= p && exp >= least && top <= emax,
        "{what}: {got:?} is no number of the format"
    );
    let unit = (top + 1 - p).max(least);
    let even = exp > unit;
    // In quarters of a unit: a power of two has a nearer neighbour below.
    let quarters = BigInt::from(sig) << (exp - unit + 2);
    let below = if exp == top && unit > least { 1 } else { 2 };
    let (low, high) = (
        at(&dyadic(&quarters - below, unit - 2)),
        at(&dyadic(&quarters + 2, unit - 2)),
    );
    assert!(
        low.is_gt() || low.is_eq() && even,
        "{what}: {got:?} is too large"
    );
    assert!(
        high.is_lt() || high.is_eq() && even,
        "{what}: {got:?} is too small"
    );
}

/// Whether the zero or the number `v` has a minus sign.
fn minus(v: &Value) -> bool {
    match v {
        Value::Float(f) => f.is_sign_negative(),
        v => exact(v).unwrap().is_negative(),
    }
}

/// An integer of 1 to 256 bits, often next to a power of two, that a type
/// holds.
fn integer(rng: &mut ChaCha8Rng) -> BigInt {
    loop {
        let bits = rng.random_range(1..=256u32);
        let n = if rng.random_bool(0.5) {
            (BigInt::from(1) << bits) + rng.random_range(-2..=2)
        } else {
            let words: Vec<u32> = (0..8).map(|_| rng.random()).collect();
            BigInt::from(BigUint::new(words) >> (256 - bits))
        };
        let n = if rng.random() { -n } else { n };
        if held(&n) {
            return n;
        }
    }
}

/// Whether INT256 or UINT256 holds `n`.
fn held(n: &BigInt) -> bool {
    {
        let one = BigInt::from(1);
        *n >= -(&one << 255u32) && *n < one << 256u32
    }
}

fn wide_int(n: &BigInt) -> Value {
    numeric::int(n.clone()).unwrap()
}

lpg_test! {
    /// rmp #560: arithmetic, comparison and equality of integers of every
    /// width are those of integers without a limit; a result that no type
    /// holds is 22003, and so is one of two INT64 values that INT64 does not
    /// hold.
    fn wide_integers_follow_the_exact_model(ctx) {
        let rng = &mut ctx.stream("integers");
        let mut refused = 0;
        for _ in 0..20_000 {
            let (x, y) = (integer(rng), integer(rng));
            let (a, b) = (wide_int(&x), wide_int(&y));
            assert_eq!(lexical::lexical(&a), x.to_string());
            assert_eq!(total_cmp(&a, &b), x.cmp(&y), "{x} <=> {y}");
            let both = i64::try_from(&x).is_ok() && i64::try_from(&y).is_ok();
            for op in OPS {
                let want = match op {
                    ArithOp::Add => &x + &y,
                    ArithOp::Sub => &x - &y,
                    ArithOp::Mul => &x * &y,
                    ArithOp::Div if y == BigInt::ZERO => {
                        assert_eq!(arith(op, &a, &b).unwrap_err().code(), "22012");
                        continue;
                    }
                    ArithOp::Div => &x / &y,
                };
                let fits = if both { i64::try_from(&want).is_ok() } else { held(&want) };
                match arith(op, &a, &b) {
                    Ok(got) => assert_eq!((got, fits), (wide_int(&want), true), "{x} {op:?} {y}"),
                    Err(e) => {
                        refused += 1;
                        assert_eq!((e.code(), fits), ("22003", false), "{x} {op:?} {y}");
                    }
                }
            }
        }
        assert!(refused > 1_000, "{refused}");
    }
}

/// A decimal of up to 38 digits and any scale.
fn decimal(rng: &mut ChaCha8Rng) -> Decimal {
    let digits = rng.random_range(1..=38);
    let limit = 10i128.pow(digits);
    let n = match rng.random_range(0..4) {
        0 => limit - 1,
        1 => limit / 10,
        _ => rng.random_range(0..limit),
    };
    let scale = rng.random_range(0..=38);
    Decimal::new(if rng.random() { -n } else { n }, scale).unwrap()
}

/// `n / d` rounded half away from zero.
fn half_away(n: &BigInt, d: &BigInt) -> BigInt {
    let twice = n.magnitude() * 2u8 + d.magnitude();
    let q = BigInt::from(twice / (d.magnitude() * 2u8));
    if (n.sign() == Sign::Minus) == (d.sign() == Sign::Minus) {
        q
    } else {
        -q
    }
}

lpg_test! {
    /// rmp #561: a sum has the larger scale, a product the sum of the scales,
    /// a quotient the larger scale plus 6, at most 38, rounded half away from
    /// zero; above 38 digits the result is 22003.
    fn decimal_arithmetic_follows_the_exact_model(ctx) {
        let rng = &mut ctx.stream("decimals");
        let mut kept = [0; 4];
        for _ in 0..20_000 {
            let x = decimal(rng);
            // Every fifth pair has an integer.
            let (b, y, t) = if rng.random_range(0..5) == 0 {
                let y = integer(rng);
                (wide_int(&y), y, 0)
            } else {
                let y = decimal(rng);
                (Value::from(y.clone()), BigInt::from(y.unscaled()), y.scale())
            };
            let a = Value::from(x.clone());
            let (x, s) = (BigInt::from(x.unscaled()), x.scale());
            let scale = s.max(t);
            let (p, q) = (&x * ten((scale - s).into()), &y * ten((scale - t).into()));
            assert_eq!(total_cmp(&a, &b), p.cmp(&q), "{a:?} <=> {b:?}");
            for (i, op) in OPS.into_iter().enumerate() {
                let (want, scale) = match op {
                    ArithOp::Add => (&p + &q, scale),
                    ArithOp::Sub => (&p - &q, scale),
                    ArithOp::Mul => (&x * &y, s + t),
                    ArithOp::Div if q == BigInt::ZERO => {
                        assert_eq!(arith(op, &a, &b).unwrap_err().code(), "22012");
                        continue;
                    }
                    ArithOp::Div => {
                        let scale = (scale + 6).min(38);
                        (half_away(&(&p * ten(scale.into())), &q), scale)
                    }
                };
                let fits = scale <= 38 && *want.magnitude() < BigUint::from(10u8).pow(38);
                match arith(op, &a, &b) {
                    Ok(Value::Numeric(n)) => {
                        let d = n.as_decimal().unwrap();
                        let got = (BigInt::from(d.unscaled()), d.scale(), true);
                        assert_eq!(got, (want, scale, fits), "{a:?} {op:?} {b:?}");
                        kept[i] += 1;
                    }
                    Ok(v) => panic!("{a:?} {op:?} {b:?}: {v:?}"),
                    Err(e) => assert_eq!((e.code(), fits), ("22003", false), "{a:?} {op:?} {b:?}"),
                }
            }
        }
        assert!(kept.iter().all(|k| *k > 1_000), "{kept:?}");
    }
}

/// A finite number of `format`, whose exponent is near that of `near`, at an
/// end of the range, or any.
fn float(rng: &mut ChaCha8Rng, format: Format, near: Option<&WideFloat>) -> WideFloat {
    let (p, emax, least) = parameters(format);
    loop {
        let words: Vec<u32> = (0..8).map(|_| rng.random()).collect();
        let bits = match rng.random_range(0..3) {
            0 => p,
            _ => rng.random_range(1..=p),
        };
        let sig = match rng.random_range(0..4) {
            // All ones, a power of two and one: the ends of a binade.
            0 => (BigUint::from(1u8) << bits) - 1u8,
            1 => (BigUint::from(1u8) << (bits - 1)) + rng.random_range(0..2u8),
            _ => (BigUint::new(words) >> (256 - bits)) | BigUint::from(1u8),
        };
        let top = match (rng.random_range(0..6), near) {
            (0, _) => rng.random_range(least..least + 2 * p),
            (1, _) => rng.random_range(emax - 3..=emax),
            (2, _) => rng.random_range(least..=emax),
            (3, _) | (_, None) => rng.random_range(-300..300),
            (_, Some(n)) => n.top() + rng.random_range(-p - 3..=p + 3),
        };
        let exp = top + 1 - sig.bits() as i64;
        if let Some(w) = WideFloat::exact(rng.random(), sig, exp)
            && w.fits(format)
        {
            return w;
        }
    }
}

lpg_test! {
    /// rmp #564: `+`, `-`, `×`, `/` and the square root of FLOAT128 and
    /// FLOAT256 give the number nearest to the exact result, ties to even,
    /// over normal and subnormal numbers and both ends of the range.
    fn wide_float_arithmetic_rounds_the_exact_result_once(ctx) {
        let rng = &mut ctx.stream("floats");
        // The numbers of FLOAT256 at the ends of its range have 80 000 digits.
        for (format, rounds) in [(Format::B128, 6_000), (Format::B256, 1_200)] {
            let (mut infinite, mut zeros) = (0, 0);
            for _ in 0..rounds {
                let x = float(rng, format, None);
                let y = float(rng, format, Some(&x));
                let (a, b) = (numeric::wide(x), numeric::wide(y));
                let (p, q) = (exact(&a).unwrap(), exact(&b).unwrap());
                for op in OPS {
                    let what = format!("{a:?} {op:?} {b:?} in {format:?}");
                    let got = numeric::float_arith(op, &a, &b, format);
                    let sum = matches!(op, ArithOp::Add | ArithOp::Sub);
                    if sum {
                        let want = p.op(op, &q);
                        let size = want.abs();
                        nearest(&got, format, &|t| size.cmp(t), &what);
                        // An exact zero is positive.
                        assert_eq!(minus(&got), want.is_negative(), "{what}: sign");
                    } else {
                        // |a| op |b| against t, without a long division.
                        let (m, n) = (p.abs(), q.abs());
                        let at = |t: &Fraction| match op {
                            ArithOp::Mul => m.op(op, &n).cmp(t),
                            _ => m.cmp(&t.op(ArithOp::Mul, &n)),
                        };
                        nearest(&got, format, &at, &what);
                        assert_eq!(minus(&got), p.is_negative() != q.is_negative(), "{what}: sign");
                    }
                    infinite += usize::from(matches!(got, Value::Float(f) if f.is_infinite()));
                    zeros += usize::from(matches!(got, Value::Float(0.0)));
                }
                if let (Value::Numeric(n), false) = (&a, p.is_negative()) {
                    let Num::Float(w) = &n.0 else { panic!("{a:?}") };
                    let got = numeric::rounded(w.sqrt(format));
                    let at = |t: &Fraction| p.cmp(&t.op(ArithOp::Mul, t));
                    nearest(&got, format, &at, &format!("SQRT({a:?}) in {format:?}"));
                }
            }
            assert!(infinite > 20 && zeros > 20, "{infinite} infinities, {zeros} zeros");
        }
    }
}

lpg_test! {
    /// rmp #564: a number of any type goes to the nearest number of each
    /// format, and fails to go only where that is an infinity.
    fn a_number_goes_to_the_nearest_float(ctx) {
        let rng = &mut ctx.stream("numbers");
        for format in [Format::B16, Format::B32, Format::B64, Format::B128, Format::B256] {
            for i in 0..3_000 {
                let v = match i % 4 {
                    0 => number(rng),
                    1 => wide_int(&integer(rng)),
                    2 => Value::from(decimal(rng)),
                    // Between two numbers of the format, or on one.
                    _ => {
                        let w = float(rng, format, None);
                        let half = WideFloat::exact(false, 1u8.into(), w.exp() - 1).unwrap();
                        match w.add(&half, Format::B256) {
                            super::wide_float::Rounded::Finite(w) => numeric::wide(w),
                            _ => numeric::wide(w),
                        }
                    }
                };
                let Some(want) = exact(&v) else { continue };
                let size = want.abs();
                let what = format!("{v:?} to {format:?}");
                let got = numeric::to_format(&v, format);
                let shown = got.clone().unwrap_or(Value::Float(f64::INFINITY));
                nearest(&shown, format, &|t| size.cmp(t), &what);
                if let Some(got) = got
                    && size.0 != BigInt::ZERO
                {
                    assert_eq!(minus(&got), want.is_negative(), "{what}: sign");
                }
                if format == Format::B64 {
                    assert_eq!(numeric::to_f64(&v).abs(), numeric::to_f64(&shown).abs(), "{what}");
                }
            }
        }
    }
}

lpg_test! {
    /// rmp #564: a decimal text is read as the nearest number, ties to even,
    /// also when its digits end just beside a halfway point; the text of a
    /// float is read back as the same number in the narrowest wide format
    /// that holds it.
    fn float_texts_are_read_as_the_nearest_number(ctx) {
        let rng = &mut ctx.stream("texts");
        for (format, rounds, most) in [(Format::B128, 3_000, 5_000), (Format::B256, 500, 80_000)] {
            for _ in 0..rounds {
                let w = float(rng, format, None);
                let v = numeric::wide(w.clone());
                let text = lexical::lexical(&v);
                if let Value::Numeric(_) = v {
                    let narrowest = if w.fits(Format::B128) { Format::B128 } else { Format::B256 };
                    assert_eq!(lexical::wide_float(&text, narrowest), Some(v.clone()), "{text}");
                }
                // The digits of the point between `w` and the number after
                // it, and those digits with a last one more or less.
                let (digits, k) = if rng.random_bool(0.3) && (-400..400).contains(&w.exp()) {
                    let half = WideFloat::exact(false, 1u8.into(), w.exp() - 1).unwrap();
                    let Fraction(n, d) = exact(&v).unwrap().abs();
                    let h = exact(&numeric::wide(half)).unwrap();
                    let Fraction(n, d) = Fraction(n, d).op(ArithOp::Add, &h);
                    let places = d.magnitude().bits() as u32;
                    let n = n * ten(places) / d * 10 + rng.random_range(-1..=1);
                    (n, -i64::from(places) - 1)
                } else {
                    let n = BigInt::from(rng.random::<u128>()) * rng.random::<u64>();
                    (n, rng.random_range(-most..most))
                };
                if digits == BigInt::ZERO {
                    continue;
                }
                let text = format!("{digits}E{k}");
                let got = WideFloat::parse(&text, format).unwrap();
                let up = ten(k.unsigned_abs() as u32);
                let at = |t: &Fraction| {
                    if k >= 0 {
                        Fraction(&digits * &up, 1.into()).cmp(t)
                    } else {
                        digits.clone().magnitude().cmp((&t.0 * &up / &t.1).magnitude())
                            .then_with(|| Fraction(digits.clone(), up.clone()).cmp(t))
                    }
                };
                nearest(&numeric::rounded(got), format, &at, &text);
            }
        }
    }
}

lpg_test! {
    /// rmp #560, #561, #564: two numbers of any types compare by exact value,
    /// have equal keys if and only if they are equal, and keys in the same
    /// order; each reads back from a record as it was written.
    fn numbers_of_all_types_have_one_order(ctx) {
        let rng = &mut ctx.stream("numbers");
        let (mut equal, mut rows) = (0, Vec::new());
        for _ in 0..30_000 {
            let a = number(rng);
            // A neighbour in another type, or any other number.
            let b = match rng.random_range(0..4) {
                0 => numeric::to_format(&a, [Format::B32, Format::B64, Format::B128][rng.random_range(0..3)])
                    .unwrap_or(Value::Float(f64::INFINITY)),
                1 => numeric::truncate(&a).and_then(numeric::int).unwrap_or(Value::Int(0)),
                _ => number(rng),
            };
            let want = match (exact(&a), exact(&b)) {
                (Some(x), Some(y)) => x.cmp(&y),
                // An infinity or NaN: the largest, and NaN above infinity.
                (x, y) => {
                    let place = |v: &Value, x: &Option<Fraction>| match (v, x) {
                        (_, Some(_)) => 1,
                        (Value::Float(f), _) if f.is_nan() => 3,
                        (Value::Float(f), _) => if *f > 0.0 { 2 } else { 0 },
                        _ => unreachable!(),
                    };
                    place(&a, &x).cmp(&place(&b, &y))
                }
            };
            assert_eq!(total_cmp(&a, &b), want, "{a:?} <=> {b:?}");
            equal += usize::from(want.is_eq());
            let of = |v: &Value| {
                let mut up = Vec::new();
                key::encode(v, &mut up);
                let mut down = Vec::new();
                key::encode_order(v, true, &mut down);
                (up, down)
            };
            let ((x, dx), (y, dy)) = (of(&a), of(&b));
            assert_eq!(x.cmp(&y), want, "the keys of {a:?} and {b:?}");
            assert_eq!(dy.cmp(&dx), want, "the descending keys of {a:?} and {b:?}");
            rows.extend([a, b]);
        }
        assert!(equal > 2_000, "{equal} equal pairs");
        let mut bytes = Vec::new();
        record::encode_row(&rows, &mut bytes).unwrap();
        let read = record::decode_row(&bytes).unwrap();
        assert_eq!(read.len(), rows.len());
        for (r, w) in read.iter().zip(&rows) {
            assert!(lexical::bit_eq(r, w), "{r:?} is not {w:?}");
        }
    }
}

/// Published values: the largest and smallest numbers of binary128 (IEEE
/// 754-2019, table 3.5, and Wikipedia, "Quadruple-precision floating-point
/// format"), whose bits are known, and constants whose binary128 bits are
/// those of `M_PIq`, `M_Eq` and `M_SQRT2q` of libquadmath.
#[test]
fn published_vectors_of_binary128() {
    for (text, bits) in [
        (
            "1.189731495357231765085759326628007016E4932",
            "7ffeffffffffffffffffffffffffffff",
        ),
        (
            "3.3621031431120935062626778173217526E-4932",
            "00010000000000000000000000000000",
        ),
        (
            "6.4751751194380251109244389582276465525E-4966",
            "00000000000000000000000000000001",
        ),
        (
            "0.3333333333333333333333333333333333333333",
            "3ffd5555555555555555555555555555",
        ),
        (
            "3.141592653589793238462643383279502884",
            "4000921fb54442d18469898cc51701b8",
        ),
        (
            "2.718281828459045235360287471352662498",
            "40005bf0a8b1457695355fb8ac404e7a",
        ),
        (
            "1.414213562373095048801688724209698079",
            "3fff6a09e667f3bcc908b2fb1366ea95",
        ),
    ] {
        let v = lexical::wide_float(text, Format::B128).unwrap();
        let Value::Numeric(n) = &v else {
            panic!("{text}: {v:?}")
        };
        let Num::Float(w) = &n.0 else {
            panic!("{text}: {v:?}")
        };
        assert_eq!(format!("{:0>32x}", w.to_bits(Format::B128)), bits, "{text}");
        let back = WideFloat::from_bits(w.to_bits(Format::B128), Format::B128);
        assert_eq!(back.as_ref(), Some(w));
    }
    // √2 of two in the format.
    let two = WideFloat::exact(false, 1u8.into(), 1).unwrap();
    let root = numeric::rounded(two.sqrt(Format::B128));
    assert_eq!(
        Some(root),
        lexical::wide_float("1.414213562373095048801688724209698079", Format::B128)
    );
    let _: &Numeric = match &lexical::wide_float("1E400", Format::B256) {
        Some(Value::Numeric(n)) => n,
        v => panic!("{v:?}"),
    };
}

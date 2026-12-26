//! The arithmetic of [`WideFloat`] against published vectors, the hardware
//! and exact integers (rmp #564): what the laws of the parent module do not
//! reach.

use num_bigint::{BigInt, BigUint};
use rand::RngExt;

use super::super::Value;
use super::super::numeric;
use super::super::wide_float::{Format, Rounded, WideFloat};
use super::{ArithOp, Fraction, dyadic, exact, float, minus, nearest, parameters};
use crate::test_support::lpg_test;

const ADD: ArithOp = ArithOp::Add;
const SUB: ArithOp = ArithOp::Sub;
const MUL: ArithOp = ArithOp::Mul;
const DIV: ArithOp = ArithOp::Div;

/// The operand that `text` writes in binary128: a hexadecimal float of C, a
/// decimal, or a special value.
fn operand(text: &str) -> Value {
    let special = match text {
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        "nan" => f64::NAN,
        "0" => 0.0,
        "-0" => -0.0,
        _ => {
            let (negative, digits) = match text.strip_prefix('-') {
                Some(t) => (true, t),
                None => (false, text),
            };
            let Some(hex) = digits.strip_prefix("0x") else {
                return numeric::rounded(WideFloat::parse(text, Format::B128).unwrap());
            };
            let (digits, exp) = hex.split_once('p').unwrap();
            let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
            let sig = [whole, fraction].concat();
            let sig = BigUint::parse_bytes(sig.as_bytes(), 16).unwrap();
            let exp = exp.parse::<i64>().unwrap() - 4 * fraction.len() as i64;
            let w = WideFloat::exact(negative, sig, exp).unwrap();
            return numeric::rounded(w.round(Format::B128));
        }
    };
    Value::Float(special)
}

/// The binary128 bits of `v` in hexadecimal; every NaN is the quiet one.
fn bits(v: &Value) -> String {
    let w = match v {
        Value::Float(f) if f.is_nan() => return "7fff8000000000000000000000000000".into(),
        Value::Float(f) if f.is_infinite() || *f == 0.0 => {
            let sign = if f.is_sign_negative() { 8 } else { 0 };
            let top = if *f == 0.0 { 0 } else { 0x7fff };
            return format!("{:04x}{:0>28}", (sign << 12) | top, "");
        }
        Value::Float(f) => WideFloat::from_f64(*f).unwrap(),
        v => match &v {
            Value::Numeric(n) => match &n.0 {
                super::Num::Float(w) => w.clone(),
                _ => panic!("{v:?}"),
            },
            _ => panic!("{v:?}"),
        },
    };
    format!("{:0>32x}", w.to_bits(Format::B128))
}

/// The vectors of LLVM compiler-rt for the rounding to nearest: operands and
/// the bits of the result. Copied from `llvmorg-20.1.0`,
/// `compiler-rt/test/builtins/Unit/{addtf3,subtf3,multf3,divtf3}_test.c`
/// (Apache-2.0 WITH LLVM-exception).
const VECTORS: [(ArithOp, &str, &str, &str); 45] = [
    (
        ADD,
        "nan",
        "0x1.23456789abcdefp+5",
        "7fff8000000000000000000000000000",
    ),
    (ADD, "inf", "inf", "7fff0000000000000000000000000000"),
    (
        ADD,
        "inf",
        "0x1.2335653452436234723489432abcdefp+5",
        "7fff0000000000000000000000000000",
    ),
    (
        ADD,
        "0x1.23456734245345543849abcdefp+5",
        "0x1.edcba52449872455634654321fp-1",
        "40042afc95c8b57961e58dd6c51eb77c",
    ),
    (ADD, "1234.0", "0.01", "40093480a3d70a3d70a3d70a3d70a3d7"),
    (
        SUB,
        "nan",
        "0x1.23456789abcdefp+5",
        "7fff8000000000000000000000000000",
    ),
    (
        SUB,
        "inf",
        "0x1.23456789abcdefp+5",
        "7fff0000000000000000000000000000",
    ),
    (
        SUB,
        "0x1.234567829a3bcdef5678ade36734p+5",
        "0x1.ee9d7c52354a6936ab8d7654321fp-1",
        "40041b8af1915166a44a7bca780a166c",
    ),
    (SUB, "1234.02", "0.01", "40093480a3d70a3d70a3d70a3d70a3d7"),
    (
        MUL,
        "nan",
        "0x1.23456789abcdefp+5",
        "7fff8000000000000000000000000000",
    ),
    (
        MUL,
        "inf",
        "0x1.23456789abcdefp+5",
        "7fff0000000000000000000000000000",
    ),
    (
        MUL,
        "0x1.2eab345678439abcdefea56782346p+5",
        "0x1.edcb34a235253948765432134674fp-1",
        "400423e7f9e3c9fcd906c2c2a85777c4",
    ),
    (
        MUL,
        "0x1.353e45674d89abacc3a2ebf3ff4ffp-50",
        "0x1.ed8764648369535adf4be3214567fp-9",
        "3fc52a163c6223fcc94c4bf0430768b4",
    ),
    (
        MUL,
        "0x1.234425696abcad34a35eeffefdcbap+456",
        "0x451.ed98d76e5d46e5f24323dff21ffp+600",
        "44293a91de5e0e94e8ed17cc2cdf64ac",
    ),
    (
        MUL,
        "0x1.4356473c82a9fabf2d22ace345defp-234",
        "0x1.eda98765476743ab21da23d45678fp-455",
        "3d4f37c1a3137caefc6807048bc2836a",
    ),
    (
        MUL,
        "0x1.23456734245345p-10000",
        "0x1.edcba524498724p-6497",
        "00000000000000000000000000000000",
    ),
    (
        MUL,
        "0x0.7fffffffffffffffffffffffffffp-16382",
        "0x1.7fffffffffffffffffffffffffffp+1",
        "00017ffffffffffffffffffffffffffc",
    ),
    (
        DIV,
        "nan",
        "0x1.23456789abcdefp+5",
        "7fff8000000000000000000000000000",
    ),
    (
        DIV,
        "0x1.23456789abcdefp+5",
        "nan",
        "7fff8000000000000000000000000000",
    ),
    (DIV, "inf", "3", "7fff0000000000000000000000000000"),
    (DIV, "inf", "-3", "ffff0000000000000000000000000000"),
    (DIV, "-inf", "3", "ffff0000000000000000000000000000"),
    (DIV, "-inf", "-3", "7fff0000000000000000000000000000"),
    (DIV, "inf", "inf", "7fff8000000000000000000000000000"),
    (DIV, "0", "0", "7fff8000000000000000000000000000"),
    (DIV, "0", "inf", "00000000000000000000000000000000"),
    (DIV, "inf", "0", "7fff0000000000000000000000000000"),
    (DIV, "1", "0", "7fff0000000000000000000000000000"),
    (DIV, "1", "-0", "ffff0000000000000000000000000000"),
    (DIV, "-1", "0", "ffff0000000000000000000000000000"),
    (DIV, "-1", "-0", "7fff0000000000000000000000000000"),
    (DIV, "1", "3", "3ffd5555555555555555555555555555"),
    (DIV, "0x1.0p-16381", "2", "00010000000000000000000000000000"),
    (
        DIV,
        "0x1.0p+0",
        "0x1.0p+0",
        "3fff0000000000000000000000000000",
    ),
    (
        DIV,
        "0x1.0p+0",
        "0x1.0000000000000001p+0",
        "3ffefffffffffffffffe000000000000",
    ),
    (DIV, "0x1.0p-16382", "2", "00008000000000000000000000000000"),
    (
        DIV,
        "0x1.0p-16382",
        "0x1p+112",
        "00000000000000000000000000000001",
    ),
    (
        DIV,
        "0x1.a23b45362464523375893ab4cdefp+5",
        "0x1.eedcbaba3a94546558237654321fp-1",
        "4004b0b72924d4070717e84356c6eba2",
    ),
    (
        DIV,
        "0x1.a2b34c56d745382f9abf2c3dfeffp-50",
        "0x1.ed2c3ba15935332532287654321fp-9",
        "3fd5b2af3f828c9b40e51f64cde8b1f2",
    ),
    (
        DIV,
        "0x1.2345f6aaaa786555f42432abcdefp+456",
        "0x1.edacbba9874f765463544dd3621fp+6400",
        "28c62e15dc464466b5a07586348557ac",
    ),
    (
        DIV,
        "0x1.2d3456f789ba6322bc665544edefp-234",
        "0x1.eddcdba39f3c8b7a36564354321fp-4455",
        "507b38442b53926622ce0f1d024e1252",
    ),
    (
        DIV,
        "0x1.2345f6b77b7a8953365433abcdefp+234",
        "0x1.edcba987d6bb3aa467754354321fp-4055",
        "50bf2e02f0798d365e6fcb6b60044078",
    ),
    (
        DIV,
        "6.72420628622418701252535563464350521E-4932",
        "2",
        "00010000000000000000000000000000",
    ),
    (
        DIV,
        "1",
        "0x1.ffffffffffffffffffffffffffffp-1",
        "3fff0000000000000000000000000001",
    ),
    // Of the add test, with the operands exchanged.
    (ADD, "0.01", "1234.0", "40093480a3d70a3d70a3d70a3d70a3d7"),
];

#[test]
fn published_arithmetic_of_binary128() {
    for (op, a, b, want) in VECTORS {
        let got = numeric::float_arith(op, &operand(a), &operand(b), Format::B128);
        assert_eq!(bits(&got), want, "{a} {op:?} {b}");
    }
}

/// The binary256 bits of constants in the crate `f256` 0.11.3
/// (`src/consts.rs`, BSD-3-Clause), an implementation that shares nothing
/// with this one; the digits are those of Python's `decimal` at 110 digits.
#[test]
fn published_constants_of_binary256() {
    let bits = |r: Rounded| match r {
        Rounded::Finite(w) => format!("{:0>64x}", w.to_bits(Format::B256)),
        r => panic!("{r:?}"),
    };
    for (text, want) in [
        (
            "3.141592653589793238462643383279502884197169399375105820974944592307816406286208998628034825",
            "40000921fb54442d18469898cc51701b839a252049c1114cf98e804177d4c762",
        ),
        (
            "2.718281828459045235360287471352662497757247093699959574966967627724076630353547594571382178",
            "400005bf0a8b1457695355fb8ac404e7a79e3b1738b079c5a6d2b53c26c8228d",
        ),
        (
            "0.693147180559945309417232121458176568075500134360255254120680009493393621969694715605863326",
            "3fffe62e42fefa39ef35793c7673007e5ed5e81e6864ce5316c5b141a2eb7175",
        ),
        (
            "2.302585092994045684017991454684364207601101488628772976033327900967572609677352480235997205",
            "4000026bb1bbb5551582dd4adac5705a61451c51fd9f3b4bbf21d078c3d0403e",
        ),
        (
            "0.318309886183790671537767526745028724068919291480912897495334688117793595268453070180227605",
            "3fffd45f306dc9c882a53f84eafa3ea69bb81b6c52b3278872083fca2c757bd7",
        ),
    ] {
        let r = WideFloat::parse(text, Format::B256).unwrap();
        assert_eq!(bits(r), want, "{text}");
    }
    for (n, want) in [
        (
            2u8,
            "3ffff6a09e667f3bcc908b2fb1366ea957d3e3adec17512775099da2f590b066",
        ),
        (
            5,
            "400001e3779b97f4a7c15f39cc0605cedc8341082276bf3a27251f86c6a11d0c",
        ),
    ] {
        let n = WideFloat::exact(false, n.into(), 0).unwrap();
        assert_eq!(bits(n.sqrt(Format::B256)), want);
    }
}

/// Zeros, infinities and NaN beside a number that only a wide format holds
/// (IEEE 754-2019, 6.1 to 6.3, 7.2 and 7.3), in both formats.
#[test]
fn special_operands() {
    for (format, exp) in [(Format::B128, 9_000), (Format::B256, 200_000)] {
        let x = WideFloat::exact(false, 3u8.into(), exp).unwrap();
        let (x, y) = (numeric::wide(x.clone()), numeric::wide(x.negate()));
        let of = |name: &str| match name {
            "x" => x.clone(),
            "-x" => y.clone(),
            name => operand(name),
        };
        for (a, op, b, want) in [
            ("x", ADD, "0", "x"),
            ("x", ADD, "-0", "x"),
            ("-0", ADD, "-x", "-x"),
            ("x", SUB, "0", "x"),
            ("0", SUB, "x", "-x"),
            ("-0", SUB, "-x", "x"),
            ("x", SUB, "x", "0"),
            ("-x", SUB, "-x", "0"),
            ("-x", ADD, "x", "0"),
            ("-0", ADD, "-0", "-0"),
            ("0", ADD, "-0", "0"),
            ("0", SUB, "0", "0"),
            ("-0", SUB, "0", "-0"),
            ("x", ADD, "inf", "inf"),
            ("x", SUB, "inf", "-inf"),
            ("-inf", ADD, "x", "-inf"),
            ("inf", SUB, "inf", "nan"),
            ("inf", ADD, "-inf", "nan"),
            ("x", ADD, "nan", "nan"),
            ("nan", SUB, "x", "nan"),
            ("x", MUL, "0", "0"),
            ("-x", MUL, "0", "-0"),
            ("-0", MUL, "x", "-0"),
            ("-0", MUL, "-x", "0"),
            ("x", MUL, "inf", "inf"),
            ("-inf", MUL, "x", "-inf"),
            ("-x", MUL, "-inf", "inf"),
            ("0", MUL, "inf", "nan"),
            ("x", MUL, "nan", "nan"),
            ("x", DIV, "0", "inf"),
            ("-x", DIV, "0", "-inf"),
            ("x", DIV, "-0", "-inf"),
            ("0", DIV, "x", "0"),
            ("-0", DIV, "x", "-0"),
            ("0", DIV, "-x", "-0"),
            ("x", DIV, "inf", "0"),
            ("-x", DIV, "inf", "-0"),
            ("-inf", DIV, "x", "-inf"),
            ("inf", DIV, "-x", "-inf"),
            ("inf", DIV, "inf", "nan"),
            ("0", DIV, "0", "nan"),
            ("nan", DIV, "x", "nan"),
        ] {
            let got = numeric::float_arith(op, &of(a), &of(b), format);
            // `Debug` tells the zeros apart, and holds one NaN.
            assert_eq!(
                format!("{got:?}"),
                format!("{:?}", of(want)),
                "{a} {op:?} {b} in {format:?}"
            );
        }
    }
}

/// `±sig × 2^exp`.
fn number(negative: bool, sig: impl Into<BigUint>, exp: i64) -> WideFloat {
    WideFloat::exact(negative, sig.into(), exp).unwrap()
}

lpg_test! {
    /// A result halfway between two numbers of the format goes to the one
    /// whose last bit is 0, whatever the operation, for normal and
    /// subnormal results.
    fn ties_go_to_the_even_number(ctx) {
        let rng = &mut ctx.stream("ties");
        for format in [Format::B16, Format::B32, Format::B64, Format::B128, Format::B256] {
            let (p, _, least) = parameters(format);
            let mut odd = 0;
            for _ in 0..400 {
                let words: Vec<u32> = (0..8).map(|_| rng.random()).collect();
                let negative = rng.random();
                // q + 1/2 units; the unit is that of a normal number of p
                // bits, or of a subnormal one of fewer.
                let (len, unit) = if rng.random() {
                    (p, rng.random_range(-p..=4))
                } else {
                    (rng.random_range(2..p), least)
                };
                let q = (BigUint::new(words) >> (256 - len)) | (BigUint::from(1u8) << (len - 1));
                odd += u32::from(q.bit(0));
                let even = &q + u8::from(q.bit(0));
                let want = Rounded::Finite(number(negative, even, unit));
                let tie = (&q << 1u8) + 1u8;

                // q units and half a unit, as a sum; half a unit less than
                // q + 1, as a difference, where q + 1 has p bits.
                let (whole, half) = (number(negative, q.clone(), unit), number(negative, 1u8, unit - 1));
                assert_eq!(whole.add(&half, format), want, "{q} + 1/2 in {format:?}");
                let above = number(negative, &q + 1u8, unit);
                assert_eq!(above.add(&half.negate(), format), want, "{q} + 1 - 1/2 in {format:?}");
                // The tie as a product, with a small factor of it if any.
                let factor = (3u8..200).step_by(2).find(|f| &tie % f == BigUint::ZERO).unwrap_or(1);
                let (a, b) = (number(negative, &tie / factor, 7), number(false, factor, unit - 8));
                assert_eq!(a.mul(&b, format), want, "{tie} / 2 as a product in {format:?}");
                assert_eq!(b.mul(&a, format), want, "{tie} / 2 as a product in {format:?}");
                // As a quotient, by a power of two and by an odd number.
                let by = number(true, factor, 5);
                let n = number(!negative, &tie * factor, unit + 4);
                assert_eq!(n.div(&by, format), want, "{tie} / 2 as a quotient in {format:?}");
                // A little to each side of the tie.
                let far = number(negative, 1u8, unit - 900);
                let sum = |x: &WideFloat| {
                    let num = BigInt::from(&tie << 899u32) + if x.is_negative() == negative { BigInt::from(1) } else { BigInt::from(-1) };
                    super::super::wide_float::round(negative, num.magnitude(), &1u8.into(), unit - 900, format)
                };
                assert_eq!(sum(&far), Rounded::Finite(number(negative, &q + 1u8, unit)), "above {q}");
                assert_eq!(sum(&far.negate()), Rounded::Finite(whole.clone()), "below {q}");
            }
            assert!((100..300).contains(&odd), "{odd} odd");
        }
    }
}

lpg_test! {
    /// The square root of drawn numbers of any size, those of a FLOAT64 and
    /// subnormal ones included, and of exact squares.
    fn square_roots(ctx) {
        let rng = &mut ctx.stream("roots");
        for (format, rounds) in [(Format::B128, 4_000), (Format::B256, 600)] {
            for _ in 0..rounds {
                let w = float(rng, format, None);
                let x = exact(&numeric::wide(w.clone())).unwrap().abs();
                let got = numeric::rounded(w.sqrt(format));
                assert!(!minus(&got), "SQRT of {w:?}");
                nearest(&got, format, &|t| x.cmp(&t.op(MUL, t)), &format!("SQRT({w:?}) in {format:?}"));
                // A root of half the precision has an exact square.
                let bits = rng.random_range(1..=format.precision() / 2);
                let words: Vec<u32> = (0..4).map(|_| rng.random()).collect();
                let root = (BigUint::new(words) >> (128 - bits)) | BigUint::from(1u8);
                let exp = rng.random_range(-3_000..3_000);
                let square = number(false, &root * &root, 2 * exp);
                assert_eq!(square.sqrt(format), Rounded::Finite(number(false, root, exp)));
            }
        }
    }
}

lpg_test! {
    /// The remainder is exact and has the sign of the dividend.
    fn remainders_are_exact(ctx) {
        let rng = &mut ctx.stream("remainders");
        let mut zeros = 0;
        for (format, rounds) in [(Format::B128, 4_000), (Format::B256, 300)] {
            for i in 0..rounds {
                let mut x = float(rng, format, None);
                let y = float(rng, format, Some(&x));
                if i % 8 == 0 {
                    // A multiple of `y`.
                    match y.mul(&number(false, 12u8, 0), format) {
                        Rounded::Finite(w) if y.sig().bits() + 4 <= format.precision().into() => x = w,
                        _ => {}
                    }
                }
                let what = format!("{x:?} % {y:?}");
                let (a, b) = (exact(&numeric::wide(x.clone())).unwrap(), exact(&numeric::wide(y.clone())).unwrap());
                let (a, b) = (a.abs(), b.abs());
                let want = Fraction((&a.0 * &b.1) % (&b.0 * &a.1), &a.1 * &b.1);
                match x.rem(&y) {
                    None => {
                        zeros += 1;
                        assert_eq!(want.0, BigInt::ZERO, "{what}");
                    }
                    Some(r) => {
                        assert_eq!(r.is_negative(), x.is_negative(), "{what}");
                        assert!(r.fits(format), "{what}");
                        let got = exact(&numeric::wide(r)).unwrap().abs();
                        assert!(got.cmp(&want).is_eq(), "{what}: {got:?}");
                    }
                }
            }
        }
        assert!(zeros > 100, "{zeros}");
    }
}

lpg_test! {
    /// The same code in FLOAT64 and FLOAT32 gives what the processor and the
    /// standard library give, bit for bit, over all bit patterns.
    fn the_narrow_formats_agree_with_the_hardware(ctx) {
        let rng = &mut ctx.stream("hardware");
        let value = |r: Rounded| match r {
            Rounded::Zero(n) => if n { -0.0 } else { 0.0 },
            Rounded::Overflow(n) => if n { f64::NEG_INFINITY } else { f64::INFINITY },
            Rounded::Finite(w) => w.to_f64(),
        };
        let mut subnormal = 0;
        for i in 0..60_000 {
            let x = f64::from_bits(rng.random());
            // Any exponent, one near that of `x`, or its inverse.
            let near = rng.random_range(-60..60i64) << 52;
            let y = match i % 4 {
                0 => f64::from_bits(rng.random()),
                1 => f64::from_bits((!x.to_bits() & 0x7FF << 52 | rng.random::<u64>() >> 12).wrapping_add_signed(near)),
                _ => f64::from_bits(x.to_bits().wrapping_add_signed(near) ^ rng.random::<u64>() >> 12),
            };
            let (Some(a), Some(b)) = (WideFloat::from_f64(x), WideFloat::from_f64(y)) else { continue };
            let same = |r: Rounded, want: f64, op: &str| {
                assert_eq!(value(r).to_bits(), want.to_bits(), "{x:?} {op} {y:?}");
            };
            same(a.add(&b, Format::B64), x + y, "+");
            same(a.mul(&b, Format::B64), x * y, "*");
            same(a.div(&b, Format::B64), x / y, "/");
            same(a.sqrt(Format::B64), x.abs().sqrt(), "sqrt");
            if let Some(r) = a.rem(&b) {
                same(Rounded::Finite(r), x % y, "%");
            }
            subnormal += u32::from((x * y).is_subnormal()) + u32::from((x / y).is_subnormal());
            // FLOAT32 operands: the FLOAT32 operation, widened.
            let (p, q) = (f32::from_bits(rng.random()), f32::from_bits(rng.random()));
            if let (Some(a), Some(b)) = (WideFloat::from_f64(p.into()), WideFloat::from_f64(q.into())) {
                same(a.add(&b, Format::B32), (p + q).into(), "f32 +");
                same(a.mul(&b, Format::B32), (p * q).into(), "f32 *");
                same(a.div(&b, Format::B32), (p / q).into(), "f32 /");
                same(a.sqrt(Format::B32), p.abs().sqrt().into(), "f32 sqrt");
            }
            // Texts, short and long, around the whole range.
            let digits = rng.random::<u128>() >> rng.random_range(0..127);
            let text = format!("{digits}E{}", rng.random_range(-370..310));
            let read = |f| value(WideFloat::parse(&text, f).unwrap());
            assert_eq!(read(Format::B64).to_bits(), text.parse::<f64>().unwrap().to_bits(), "{text}");
            assert_eq!(read(Format::B32) as f32, text.parse::<f32>().unwrap(), "{text}");
        }
        assert!(subnormal > 100, "{subnormal}");
    }
}

/// Texts at the exact ends of the range of each format, whose digits are all
/// written, and with one unit more or less in the last one: where a number
/// becomes an infinity, and where it becomes a zero.
#[test]
fn texts_at_the_ends_of_the_range() {
    let one = BigUint::from(1u8);
    for format in [
        Format::B16,
        Format::B32,
        Format::B64,
        Format::B128,
        Format::B256,
    ] {
        let (p, emax, least) = parameters(format);
        let read = |text: &str| WideFloat::parse(text, format).unwrap();
        // Halfway from the largest number to the next power of two.
        let largest = number(false, (&one << p) - 1u8, emax + 1 - p);
        let limit = ((&one << (p + 1)) - 1u8) << (emax - p);
        assert_eq!(
            read(&limit.to_string()),
            Rounded::Overflow(false),
            "{format:?}"
        );
        assert_eq!(
            read(&format!("-{limit}")),
            Rounded::Overflow(true),
            "{format:?}"
        );
        let below = &limit - 1u8;
        assert_eq!(
            read(&below.to_string()),
            Rounded::Finite(largest),
            "{format:?}"
        );
        // Half the least number, 2^(least - 1) = 5^k × 10^-k, a tie with 0.
        let k = 1 - least;
        let half = BigUint::from(5u8).pow(k as u32);
        let smallest = Rounded::Finite(number(false, 1u8, least));
        assert_eq!(
            read(&format!("{half}E-{k}")),
            Rounded::Zero(false),
            "{format:?}"
        );
        assert_eq!(
            read(&format!("-{half}E-{k}")),
            Rounded::Zero(true),
            "{format:?}"
        );
        assert_eq!(
            read(&format!("{}E-{k}", &half + 1u8)),
            smallest,
            "{format:?}"
        );
        // A digit far beyond those that are kept still breaks the tie.
        let zeros = "0".repeat(200_000);
        assert_eq!(
            read(&format!("{half}{zeros}E-{}", k + 200_000)),
            Rounded::Zero(false)
        );
        assert_eq!(
            read(&format!("{half}{zeros}1E-{}", k + 200_001)),
            smallest,
            "{format:?}"
        );
        // Three halves of the least number: a tie between 1 and 2.
        let more = &half * 3u8;
        let two = Rounded::Finite(number(false, 2u8, least));
        assert_eq!(read(&format!("{more}E-{k}")), two, "{format:?}");
        assert_eq!(
            read(&format!("{}E-{k}", &more - 1u8)),
            smallest,
            "{format:?}"
        );
    }
    for (text, want) in [
        ("0", Rounded::Zero(false)),
        ("-0.000E99999999999999999999", Rounded::Zero(true)),
        ("1E99999999999999999999", Rounded::Overflow(false)),
        ("-1E-99999999999999999999", Rounded::Zero(true)),
    ] {
        assert_eq!(WideFloat::parse(text, Format::B256), Some(want), "{text}");
    }
    let small = exact(&numeric::wide(number(false, 1u8, -5))).unwrap();
    assert!(small.cmp(&dyadic(1.into(), -5)).is_eq());
}

/// SplitMix64, as `mpfr_vectors.py` has it.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
}

/// The bits of a finite number other than zero of `format`: `Format.draw` of
/// `mpfr_vectors.py`. A third of them are subnormal or at an end of the
/// range, others near `near`, and some have few digits, which gives ties.
fn drawn(r: &mut SplitMix, format: Format, near: Option<&BigUint>) -> BigUint {
    let (p, emax, _) = parameters(format);
    let width: u32 = if format == Format::B128 { 128 } else { 256 };
    let fields = 2 * emax as u64 + 1;
    let kind = r.next();
    let raw = (0..4).fold(BigUint::ZERO, |raw, _| {
        raw << 64u8 | BigUint::from(r.next())
    });
    let ones = (BigUint::from(1u8) << (p - 1)) - 1u8;
    let mut fraction = raw & &ones;
    match kind >> 8 & 7 {
        0 => fraction = BigUint::ZERO,
        1 => fraction = ones,
        2 => fraction = fraction >> (p / 2) << (p / 2),
        _ => {}
    }
    let pick = r.next();
    let field = match (kind & 7, near) {
        (0, _) => pick % fields,
        (1, _) => 0,
        (2, _) => 1 + pick % 200,
        (3, _) => fields - 1 - pick % 4,
        (_, None) => emax as u64 - 300 + pick % 600,
        (_, Some(near)) => {
            let around = u64::try_from(near >> (p - 1)).unwrap() % (1 << (i64::from(width) - p));
            let around = around as i64 + (pick % (2 * p as u64)) as i64 - p;
            around.clamp(0, fields as i64 - 1) as u64
        }
    };
    if field == 0 && fraction == BigUint::ZERO {
        fraction = BigUint::from(1u8);
    }
    BigUint::from(kind >> 63) << (width - 1) | BigUint::from(field) << (p - 1) | fraction
}

/// 10 000 results of each operation in each format, computed by GNU MPFR
/// 4.2.2 at 113 and 237 bits: `docs/evidence/sprint-14/mpfr_vectors.py`
/// draws the operands that this test draws, and prints these FNV-1a digests
/// of the bits of the results. Given an operation and a format it prints the
/// vectors, to find one that differs.
#[test]
fn the_arithmetic_agrees_with_mpfr() {
    let ops = ["add", "sub", "mul", "div", "sqrt", "parse"];
    for (format, width, digests) in [
        (
            Format::B128,
            128u32,
            [
                0x5a90_3cee_1260_1e63_u64,
                0x013c_e98f_3e1c_92e9,
                0xfd7e_16e2_7c1b_2e9d,
                0xcc0a_5b86_67d0_9c7b,
                0x4d08_a80d_3f45_a68b,
                0x5f1d_7591_a3e5_33b8,
            ],
        ),
        (
            Format::B256,
            256,
            [
                0x0680_cbea_afed_3800,
                0x2142_7e5b_4d1a_1126,
                0x5d54_b1f1_37cb_cf4a,
                0x50f1_3180_a93c_df24,
                0x2a8f_1127_69ab_c0a2,
                0x730b_9529_2e0a_8333,
            ],
        ),
    ] {
        let (p, emax, _) = parameters(format);
        for (i, (op, want)) in ops.into_iter().zip(digests).enumerate() {
            let mut r = SplitMix(u64::from(width) * 100 + i as u64);
            let mut digest = 0xcbf2_9ce4_8422_2325_u64;
            for _ in 0..10_000 {
                let a = drawn(&mut r, format, None);
                let x = WideFloat::from_bits(a.clone(), format).unwrap();
                let result = match op {
                    "parse" => {
                        let digits =
                            (0..3).fold(BigUint::ZERO, |d, _| d << 64u8 | BigUint::from(r.next()));
                        let digits = digits >> (r.next() % 190);
                        let span = if width == 128 { 5_100 } else { 79_200 };
                        let exp = (r.next() % (2 * span)) as i64 - span as i64;
                        WideFloat::parse(&format!("{digits}E{exp}"), format).unwrap()
                    }
                    "sqrt" => x.sqrt(format),
                    op => {
                        let y = drawn(&mut r, format, Some(&a));
                        let y = WideFloat::from_bits(y, format).unwrap();
                        match op {
                            "add" => x.add(&y, format),
                            "sub" => x.add(&y.negate(), format),
                            "mul" => x.mul(&y, format),
                            _ => x.div(&y, format),
                        }
                    }
                };
                let sign = |negative| BigUint::from(u8::from(negative)) << (width - 1);
                let bits = match result {
                    Rounded::Zero(n) => sign(n),
                    Rounded::Overflow(n) => sign(n) | BigUint::from(2 * emax as u64 + 1) << (p - 1),
                    Rounded::Finite(w) => w.to_bits(format),
                };
                let mut bytes = bits.to_bytes_le();
                bytes.resize(width as usize / 8, 0);
                for b in bytes {
                    digest = (digest ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
                }
            }
            assert_eq!(digest, want, "{op} in {format:?}: got {digest:016x}");
        }
    }
}

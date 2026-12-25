//! Binary floating point numbers wider than FLOAT64, and the rounding of
//! every binary format (GV20 to GV26).
//!
//! A [`WideFloat`] is a finite number `±sig × 2^exp` held exactly, with an
//! odd significand, so equal numbers have equal fields. It has no format of
//! its own: a FLOAT128 or FLOAT256 value is a `WideFloat` that was rounded
//! to that [`Format`]. Each operation computes the exact result, or enough
//! of its bits with a sticky bit, and rounds once, to nearest, ties to even
//! (IA004), as IEEE 754-2019, 4.3.1 and 5.4.1, asks. Infinities, NaN and
//! zero are FLOAT64 values and never appear here.
//!
//! The significands use `num-bigint`. The crate `f256` 0.11.3 (BSD-3-Clause)
//! was the planned source of a port; its arithmetic needs about 8 000 lines
//! and four table crates, while exact arithmetic with one rounding function
//! serves every format.

use std::cmp::Ordering;
use std::fmt;

use num_bigint::BigUint;

/// A binary interchange format of IEEE 754-2019, table 3.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Format {
    /// FLOAT16.
    B16,
    /// FLOAT32.
    B32,
    /// FLOAT64.
    B64,
    /// FLOAT128.
    B128,
    /// FLOAT256.
    B256,
}

impl Format {
    /// The format of `FLOAT<bits>`.
    pub(crate) fn of_bits(bits: u16) -> Format {
        match bits {
            16 => Format::B16,
            32 => Format::B32,
            64 => Format::B64,
            128 => Format::B128,
            _ => Format::B256,
        }
    }

    /// The bits of the significand, the implicit one included.
    pub(crate) fn precision(self) -> u32 {
        match self {
            Format::B16 => 11,
            Format::B32 => 24,
            Format::B64 => 53,
            Format::B128 => 113,
            Format::B256 => 237,
        }
    }

    /// The largest exponent of a leading bit.
    fn emax(self) -> i64 {
        match self {
            Format::B16 => 15,
            Format::B32 => 127,
            Format::B64 => 1023,
            Format::B128 => 16_383,
            Format::B256 => 262_143,
        }
    }

    /// The bits of the interchange format.
    fn width(self) -> u64 {
        match self {
            Format::B16 => 16,
            Format::B32 => 32,
            Format::B64 => 64,
            Format::B128 => 128,
            Format::B256 => 256,
        }
    }

    /// The exponent of the last bit of a subnormal number.
    fn least(self) -> i64 {
        2 - self.emax() - i64::from(self.precision())
    }

    /// The decimal digits that every text survives, and those that every
    /// value of the format needs.
    fn digits(self) -> (u32, u32) {
        match self {
            Format::B16 => (3, 5),
            Format::B32 => (6, 9),
            Format::B64 => (15, 17),
            Format::B128 => (33, 36),
            Format::B256 => (71, 73),
        }
    }
}

/// A result rounded to a [`Format`]; a flag is whether it is negative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Rounded {
    /// Zero, or a number too small for the format.
    Zero(bool),
    /// A finite number.
    Finite(WideFloat),
    /// A number beyond the format's range.
    Overflow(bool),
}

/// A finite binary number other than zero: `±sig × 2^exp`, `sig` odd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WideFloat {
    negative: bool,
    sig: BigUint,
    exp: i64,
}

/// `num / den × 2^exp`, for `den > 0`, rounded to `format` (IA004: to
/// nearest, ties to even).
pub(crate) fn round(
    negative: bool,
    num: &BigUint,
    den: &BigUint,
    exp: i64,
    format: Format,
) -> Rounded {
    if num.bits() == 0 {
        // An exact zero is positive in this rounding (IEEE 754, 6.3).
        return Rounded::Zero(false);
    }
    // At least precision + 2 bits of the quotient, then a sticky bit.
    let want = u64::from(format.precision()) + 2 + den.bits();
    let up = want.saturating_sub(num.bits());
    let n = num << up;
    let (mut q, rest) = (&n / den, &n % den);
    let mut e = exp - up as i64;
    // The last bit that the format keeps, for this magnitude.
    let top = q.bits() as i64 - 1 + e;
    let last = (top + 1 - i64::from(format.precision())).max(format.least());
    if last > e {
        let drop = (last - e) as u64;
        if drop > q.bits() + 1 {
            return Rounded::Zero(negative);
        }
        let half = q.bit(drop - 1);
        let below = rest.bits() != 0 || q.trailing_zeros().is_some_and(|z| z < drop - 1);
        q >>= drop;
        if half && (below || q.bit(0)) {
            q += 1u8;
        }
        e = last;
    }
    match WideFloat::exact(negative, q, e) {
        None => Rounded::Zero(negative),
        Some(w) if w.top() > format.emax() => Rounded::Overflow(negative),
        Some(w) => Rounded::Finite(w),
    }
}

/// More digits than any halfway point between two numbers of a format has:
/// the last bit of one is 2^-262 379, which ends after as many decimal
/// places, 78 984 of them zeros.
const MOST_DIGITS: usize = 190_000;

/// `10^n`.
fn pow10(n: u32) -> BigUint {
    BigUint::from(10u8).pow(n)
}

impl WideFloat {
    /// `±sig × 2^exp` exactly; `None` for zero.
    pub(crate) fn exact(negative: bool, sig: BigUint, exp: i64) -> Option<WideFloat> {
        let zeros = sig.trailing_zeros()?;
        Some(WideFloat {
            negative,
            sig: sig >> zeros,
            exp: exp + zeros as i64,
        })
    }

    /// The exact number that `f` holds; `None` for zero, an infinity and
    /// NaN.
    pub(crate) fn from_f64(f: f64) -> Option<WideFloat> {
        if !f.is_finite() {
            return None;
        }
        let bits = f.to_bits();
        let field = ((bits >> 52) & 0x7FF) as i64;
        let fraction = bits & ((1 << 52) - 1);
        let (sig, exp) = if field == 0 {
            (fraction, -1074)
        } else {
            (fraction | 1 << 52, field - 1075)
        };
        WideFloat::exact(f.is_sign_negative(), sig.into(), exp)
    }

    /// Whether the number is below zero.
    pub(crate) fn is_negative(&self) -> bool {
        self.negative
    }

    /// The odd significand.
    pub(crate) fn sig(&self) -> &BigUint {
        &self.sig
    }

    /// The exponent of the significand's last bit.
    pub(crate) fn exp(&self) -> i64 {
        self.exp
    }

    /// The exponent of the leading bit.
    pub(crate) fn top(&self) -> i64 {
        self.sig.bits() as i64 - 1 + self.exp
    }

    /// Whether the number is a value of `format`.
    pub(crate) fn fits(&self, format: Format) -> bool {
        self.sig.bits() <= u64::from(format.precision())
            && self.exp >= format.least()
            && self.top() <= format.emax()
    }

    /// The IEEE 754 bits of the number in `format`, which holds it.
    pub(crate) fn to_bits(&self, format: Format) -> BigUint {
        let fraction = u64::from(format.precision()) - 1;
        let mut bits = &self.sig << (self.exp - self.unit(format)) as u64;
        if self.top() > -format.emax() {
            // The leading bit is implicit: it adds 1 to the exponent field.
            let field = (self.top() + format.emax() - 1) as u64;
            bits += BigUint::from(field) << fraction;
        }
        bits.set_bit(format.width() - 1, self.negative);
        bits
    }

    /// The exponent of the last bit of the significand in `format`.
    fn unit(&self, format: Format) -> i64 {
        (self.top() + 1 - i64::from(format.precision())).max(format.least())
    }

    /// The number whose IEEE 754 bits in `format` are `bits`; `None` for a
    /// zero, an infinity and NaN.
    pub(crate) fn from_bits(mut bits: BigUint, format: Format) -> Option<WideFloat> {
        let fraction = u64::from(format.precision()) - 1;
        let negative = bits.bit(format.width() - 1);
        bits.set_bit(format.width() - 1, false);
        let field = i64::try_from(&bits >> fraction).ok()?;
        if field > 2 * format.emax() {
            return None;
        }
        if field == 0 {
            return WideFloat::exact(negative, bits, format.least());
        }
        let sig = bits - (BigUint::from((field - 1) as u64) << fraction);
        WideFloat::exact(negative, sig, format.least() + field - 1)
    }

    /// The number rounded to `format`.
    pub(crate) fn round(&self, format: Format) -> Rounded {
        round(self.negative, &self.sig, &1u8.into(), self.exp, format)
    }

    /// The nearest FLOAT64, ties to even, an infinity beyond its range.
    #[must_use]
    pub fn to_f64(&self) -> f64 {
        let magnitude = match self.round(Format::B64) {
            Rounded::Zero(_) => 0.0,
            Rounded::Overflow(_) => f64::INFINITY,
            Rounded::Finite(w) => {
                // At most 53 bits and in range, so the bits are exact.
                let sig = w.sig.iter_u64_digits().next().unwrap_or(0);
                let shift = u64::from(sig.leading_zeros()) - 11;
                let field = w.exp - shift as i64 + 1075;
                if field > 0 {
                    f64::from_bits(((field as u64) << 52) | ((sig << shift) & ((1 << 52) - 1)))
                } else {
                    f64::from_bits(sig << (w.exp + 1074))
                }
            }
        };
        if self.negative { -magnitude } else { magnitude }
    }

    /// The number with the other sign.
    pub(crate) fn negate(&self) -> WideFloat {
        WideFloat {
            negative: !self.negative,
            ..self.clone()
        }
    }

    /// `self + other`, rounded to `format`.
    pub(crate) fn add(&self, other: &WideFloat, format: Format) -> Rounded {
        let (large, small) = if self.top() >= other.top() {
            (self, other)
        } else {
            (other, self)
        };
        // Below this bit of the sum is neither a bit of the larger number
        // nor a point where the rounding changes: a smaller number that ends
        // there has the effect of any other one, and needs no long shift.
        let end = large.exp.min(large.top() - i64::from(format.precision())) - 3;
        if small.top() < end {
            let tiny = WideFloat {
                negative: small.negative,
                sig: 1u8.into(),
                exp: end - 1,
            };
            return large.sum(&tiny, format);
        }
        self.sum(other, format)
    }

    fn sum(&self, other: &WideFloat, format: Format) -> Rounded {
        let exp = self.exp.min(other.exp);
        let a = &self.sig << (self.exp - exp) as u64;
        let b = &other.sig << (other.exp - exp) as u64;
        let (negative, sum) = if self.negative == other.negative {
            (self.negative, a + b)
        } else if a >= b {
            (self.negative, a - b)
        } else {
            (other.negative, b - a)
        };
        round(negative, &sum, &1u8.into(), exp, format)
    }

    /// `self × other`, rounded to `format`.
    pub(crate) fn mul(&self, other: &WideFloat, format: Format) -> Rounded {
        round(
            self.negative != other.negative,
            &(&self.sig * &other.sig),
            &1u8.into(),
            self.exp + other.exp,
            format,
        )
    }

    /// `self / other`, rounded to `format`.
    pub(crate) fn div(&self, other: &WideFloat, format: Format) -> Rounded {
        round(
            self.negative != other.negative,
            &self.sig,
            &other.sig,
            self.exp - other.exp,
            format,
        )
    }

    /// The remainder of `self / other` with the sign of `self`, which is
    /// exact; `None` for zero.
    pub(crate) fn rem(&self, other: &WideFloat) -> Option<WideFloat> {
        if self.top() < other.top() {
            return Some(self.clone());
        }
        // Both as multiples of the smaller unit. The power of two that this
        // gives `self` can be long: only its remainder is computed.
        let (n, exp) = if self.exp >= other.exp {
            let up = BigUint::from((self.exp - other.exp) as u64);
            let power = BigUint::from(2u8).modpow(&up, &other.sig);
            ((&self.sig % &other.sig) * power % &other.sig, other.exp)
        } else {
            let by = &other.sig << (other.exp - self.exp) as u64;
            (&self.sig % by, self.exp)
        };
        WideFloat::exact(self.negative, n, exp)
    }

    /// A FLOAT64 and a power of two whose product is near the number: the
    /// nearest FLOAT64 and 0 unless its exponent is too large or small.
    pub(crate) fn split(&self) -> (f64, i64) {
        let top = self.top();
        if (-1022..=1022).contains(&top) {
            return (self.to_f64(), 0);
        }
        let near_one = WideFloat {
            exp: self.exp - top,
            ..self.clone()
        };
        (near_one.to_f64(), top)
    }

    /// The square root of the magnitude, rounded to `format`.
    pub(crate) fn sqrt(&self, format: Format) -> Rounded {
        // sig × 2^exp = n × 2^(2h), with n long enough for precision + 2
        // bits of the root; an inexact root gets one more, sticky, bit.
        let want = 2 * (u64::from(format.precision()) + 3);
        let mut up = want.saturating_sub(self.sig.bits());
        if (self.exp - up as i64) % 2 != 0 {
            up += 1;
        }
        let n = &self.sig << up;
        let root = n.sqrt();
        let sticky = &root * &root != n;
        let exp = (self.exp - up as i64) / 2;
        let sig = (root << 1u8) + u8::from(sticky);
        round(false, &sig, &1u8.into(), exp - 1, format)
    }

    /// The number that `text` writes (an optional sign, digits with an
    /// optional point, an optional exponent), rounded to `format`; `None`
    /// for other text.
    pub(crate) fn parse(text: &str, format: Format) -> Option<Rounded> {
        let (negative, rest) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
            Some((m, e)) => {
                let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                // An exponent beyond i64 is as good as its limit.
                let n = digits.parse::<i64>().unwrap_or(i64::MAX / 4);
                (m, if e.starts_with('-') { -n } else { n })
            }
            None => (rest, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = [whole, fraction].concat();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut significant = digits.trim_start_matches('0').to_owned();
        if significant.is_empty() {
            return Some(Rounded::Zero(negative));
        }
        let mut scale = exponent.saturating_sub(fraction.len() as i64);
        if significant.len() > MOST_DIGITS {
            // The rest can only tell a number from a halfway point.
            scale = scale.saturating_add((significant.len() - MOST_DIGITS) as i64 - 1);
            let rest = significant.split_off(MOST_DIGITS);
            significant.push(if rest.bytes().all(|b| b == b'0') {
                '0'
            } else {
                '1'
            });
        }
        // Beyond every format, whatever the digits: do not build the power.
        let magnitude = scale.saturating_add(significant.len() as i64);
        if magnitude > 80_000 {
            return Some(Rounded::Overflow(negative));
        }
        if magnitude < -80_000 {
            return Some(Rounded::Zero(negative));
        }
        let n = BigUint::parse_bytes(significant.as_bytes(), 10)?;
        let power = pow10(u32::try_from(scale.unsigned_abs()).ok()?);
        Some(if scale >= 0 {
            round(negative, &(n * power), &1u8.into(), 0, format)
        } else {
            round(negative, &n, &power, 0, format)
        })
    }

    /// The magnitude as `digits` decimal digits `d` and an exponent `k` with
    /// value ≈ `d × 10^k`, rounded half to even.
    fn decimal(&self, digits: u32) -> (BigUint, i64) {
        // The number of digits before the point, less one, may be one too
        // small or too large: the loop corrects it.
        let mut lead = (self.top() as f64 * std::f64::consts::LOG10_2).floor() as i64;
        loop {
            let k = lead + 1 - i64::from(digits);
            let (mut num, mut den) = (self.sig.clone(), BigUint::from(1u8));
            if self.exp >= 0 {
                num <<= self.exp as u64;
            } else {
                den <<= self.exp.unsigned_abs();
            }
            let power = pow10(k.unsigned_abs() as u32);
            if k >= 0 {
                den *= power;
            } else {
                num *= power;
            }
            let (mut q, rest) = (&num / &den, &num % &den);
            match (rest * 2u8).cmp(&den) {
                Ordering::Greater => q += 1u8,
                Ordering::Equal if q.bit(0) => q += 1u8,
                _ => {}
            }
            if q < pow10(digits - 1) {
                lead -= 1;
            } else if q >= pow10(digits) {
                lead += 1;
            } else {
                return (q, k);
            }
        }
    }

    /// Compares two numbers.
    pub(crate) fn order(&self, other: &WideFloat) -> Ordering {
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let magnitude = self.top().cmp(&other.top()).then_with(|| {
            // The same leading exponent: align the shorter significand.
            let (a, b) = (self.sig.bits(), other.sig.bits());
            let bits = a.max(b);
            (&self.sig << (bits - a)).cmp(&(&other.sig << (bits - b)))
        });
        if self.negative {
            magnitude.reverse()
        } else {
            magnitude
        }
    }
}

impl fmt::Display for WideFloat {
    /// The shortest scientific form, of at least the digits that every text
    /// survives, that reads back as the same number in its narrowest wide
    /// format: `1.5E400`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let format = if self.fits(Format::B128) {
            Format::B128
        } else {
            Format::B256
        };
        let (least, most) = format.digits();
        let magnitude = WideFloat {
            negative: false,
            ..self.clone()
        };
        let mut text = String::new();
        for digits in least..=most {
            let (d, k) = magnitude.decimal(digits);
            let all = d.to_string();
            let (first, rest) = all.split_at(1);
            let rest = rest.trim_end_matches('0');
            let rest = if rest.is_empty() { "0" } else { rest };
            text = format!("{first}.{rest}E{}", k + i64::from(digits) - 1);
            if WideFloat::parse(&text, format) == Some(Rounded::Finite(magnitude.clone())) {
                break;
            }
        }
        if self.negative {
            f.write_str("-")?;
        }
        f.write_str(&text)
    }
}

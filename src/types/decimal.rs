//! Exact decimal numbers (GV17, GL04 to GL06).
//!
//! A decimal is an integer coefficient and a scale: `unscaled × 10^-scale`.
//! The coefficient has at most [`MAX_DIGITS`] digits (ID034, IL011), which
//! an `i128` holds. The scale belongs to the value, so `1.20` prints as it
//! was written, and two decimals are equal when they are the same number.
//!
//! Ported from `tamnd/zu` @ `a821319` `crates/zu-common/src/decimal.rs`
//! (Apache-2.0). Changes: intermediate results have unlimited precision
//! (`num-bigint`), so an operation fails only when its result does not fit;
//! the comparison is exact at every scale; the coefficient is held to 38
//! digits, not to the range of `i128`. The arithmetic is in `numeric.rs`,
//! with that of the integers.

use std::cmp::Ordering;
use std::fmt;

use num_bigint::{BigInt, Sign};

/// The most digits a decimal may have (ID034, IL011).
pub(crate) const MAX_DIGITS: u16 = 38;

/// The largest coefficient: 10^38 − 1.
const MAX_UNSCALED: i128 = 10i128.pow(38) - 1;

/// An exact decimal number: `unscaled × 10^-scale` (GV17).
#[derive(Debug, Clone, Copy)]
pub struct Decimal {
    unscaled: i128,
    scale: u16,
}

/// `10^n`.
pub(crate) fn pow10(n: u32) -> BigInt {
    BigInt::from(10u8).pow(n)
}

/// `n / d` rounded half away from zero (IA005, IA021), for `d > 0`.
pub(crate) fn div_round(n: &BigInt, d: &BigInt) -> BigInt {
    let twice = n.magnitude() * 2u8 + d.magnitude();
    let q = twice / (d.magnitude() * 2u8);
    BigInt::from_biguint(
        if n.sign() == Sign::Minus {
            Sign::Minus
        } else {
            Sign::Plus
        },
        q,
    )
}

/// The coefficient at `scale` of the number that `text` writes, in the
/// syntax of [`Decimal::parse`]: the digits after it are dropped, or rounded
/// half away from zero if `nearest` holds. `None` for other text and for a
/// coefficient of more than 80 digits, which no exact type holds.
pub(crate) fn coefficient(text: &str, scale: u16, nearest: bool) -> Option<BigInt> {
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
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(BigInt::default());
    }
    // The digits that the coefficient has: more than are written, or fewer.
    let len = digits.len() as i64;
    let kept = len
        .saturating_add(exponent)
        .saturating_add(i64::from(scale) - fraction.len() as i64);
    if kept > 80 {
        return None;
    }
    let kept = match usize::try_from(kept) {
        Ok(kept) => kept,
        Err(_) => return Some(BigInt::default()),
    };
    let mut n = match digits.get(..kept) {
        Some("") => BigInt::default(),
        Some(d) => BigInt::parse_bytes(d.as_bytes(), 10)?,
        None => BigInt::parse_bytes(digits.as_bytes(), 10)? * pow10((kept - digits.len()) as u32),
    };
    if nearest && digits.as_bytes().get(kept).is_some_and(|b| *b >= b'5') {
        n += 1u8;
    }
    Some(if negative { -n } else { n })
}

impl Decimal {
    /// The decimal `unscaled × 10^-scale`; `None` when the coefficient has
    /// more than 38 digits or the scale is above 38.
    #[must_use]
    pub fn new(unscaled: i128, scale: u16) -> Option<Decimal> {
        (scale <= MAX_DIGITS && (-MAX_UNSCALED..=MAX_UNSCALED).contains(&unscaled))
            .then_some(Decimal { unscaled, scale })
    }

    /// As [`Decimal::new`], from a coefficient of any size.
    pub(crate) fn from_big(unscaled: &BigInt, scale: u16) -> Option<Decimal> {
        Decimal::new(i128::try_from(unscaled).ok()?, scale)
    }

    /// The coefficient.
    #[must_use]
    pub fn unscaled(&self) -> i128 {
        self.unscaled
    }

    /// The number of digits after the point.
    #[must_use]
    pub fn scale(&self) -> u16 {
        self.scale
    }

    /// Whether the number is zero.
    pub(crate) fn is_zero(&self) -> bool {
        self.unscaled == 0
    }

    /// The number of digits of the coefficient: the precision that the
    /// value needs. Zero has one digit.
    pub(crate) fn digits(&self) -> u16 {
        self.unscaled.unsigned_abs().checked_ilog10().unwrap_or(0) as u16 + 1
    }

    /// Whether the value belongs to `DECIMAL(precision, scale)` without
    /// rounding.
    pub(crate) fn conforms(&self, precision: u16, scale: u16) -> bool {
        self.round_to(scale)
            .is_some_and(|d| d == *self && d.digits() <= precision)
    }

    /// The number at `scale`, rounded half away from zero (IA005); `None`
    /// when the result has more than 38 digits.
    pub(crate) fn round_to(&self, scale: u16) -> Option<Decimal> {
        let n = BigInt::from(self.unscaled);
        let n = if scale >= self.scale {
            n * pow10(u32::from(scale - self.scale))
        } else {
            div_round(&n, &pow10(u32::from(self.scale - scale)))
        };
        Decimal::from_big(&n, scale)
    }

    /// The same number with the smallest scale: `1.50` as `1.5`.
    pub(crate) fn reduced(&self) -> Decimal {
        let mut d = *self;
        while d.scale > 0 && d.unscaled % 10 == 0 {
            d.unscaled /= 10;
            d.scale -= 1;
        }
        d
    }

    /// The largest whole number not above the value, as a decimal of scale 0.
    pub(crate) fn floor(&self) -> Decimal {
        let by = 10i128.pow(u32::from(self.scale));
        Decimal {
            unscaled: self.unscaled.div_euclid(by),
            scale: 0,
        }
    }

    /// The smallest whole number not below the value, as a decimal of
    /// scale 0.
    pub(crate) fn ceil(&self) -> Decimal {
        self.negate().floor().negate()
    }

    /// The value with the other sign.
    pub(crate) fn negate(&self) -> Decimal {
        Decimal {
            unscaled: -self.unscaled,
            scale: self.scale,
        }
    }

    /// The nearest FLOAT64, ties to even.
    #[must_use]
    pub fn to_f64(&self) -> f64 {
        // The standard library rounds a decimal text correctly at any length.
        format!("{}e-{}", self.unscaled, self.scale)
            .parse()
            .unwrap_or(f64::NAN)
    }

    /// The number that `text` writes, exactly: an optional sign, digits with
    /// an optional point, an optional exponent. The scale is the number of
    /// digits after the point less the exponent, at least 0. `None` for
    /// other text and for a number of more than 38 digits or a scale above
    /// 38.
    pub(crate) fn parse(text: &str) -> Option<Decimal> {
        let (negative, rest) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i64>().ok()?),
            None => (rest, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if whole.is_empty() && fraction.is_empty() {
            return None;
        }
        let mut unscaled: i128 = 0;
        for b in whole.bytes().chain(fraction.bytes()) {
            if !b.is_ascii_digit() {
                return None;
            }
            unscaled = unscaled
                .checked_mul(10)?
                .checked_add(i128::from(b - b'0'))?;
        }
        let mut scale = i64::try_from(fraction.len()).ok()?.checked_sub(exponent)?;
        if unscaled == 0 {
            scale = scale.clamp(0, i64::from(MAX_DIGITS));
        }
        if scale < 0 {
            let up = 10i128.checked_pow(u32::try_from(-scale).ok()?)?;
            unscaled = unscaled.checked_mul(up)?;
            scale = 0;
        }
        Decimal::new(
            if negative { -unscaled } else { unscaled },
            u16::try_from(scale).ok()?,
        )
    }
}

impl std::str::FromStr for Decimal {
    type Err = ParseDecimalError;

    /// The number that `text` writes, exactly: `-12.50` has scale 2.
    fn from_str(text: &str) -> Result<Decimal, ParseDecimalError> {
        Decimal::parse(text).ok_or(ParseDecimalError(()))
    }
}

/// The error of a text that is no number of up to 38 digits, 38 of them after
/// the point at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseDecimalError(());

impl fmt::Display for ParseDecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the text is not a decimal number of up to 38 digits")
    }
}

impl std::error::Error for ParseDecimalError {}

impl From<i64> for Decimal {
    fn from(i: i64) -> Decimal {
        Decimal {
            unscaled: i.into(),
            scale: 0,
        }
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Decimal) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Decimal {}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Decimal) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Decimal) -> Ordering {
        let scale = self.scale.max(other.scale);
        let small = |d: &Decimal| {
            d.unscaled
                .checked_mul(10i128.pow(u32::from(scale - d.scale)))
        };
        if let (Some(a), Some(b)) = (small(self), small(other)) {
            return a.cmp(&b);
        }
        let at = |d: &Decimal| BigInt::from(d.unscaled) * pow10(u32::from(scale - d.scale));
        at(self).cmp(&at(other))
    }
}

impl fmt::Display for Decimal {
    /// The digits with a point before the last `scale` ones: `-0.05`,
    /// `1.20`, `12`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scale = usize::from(self.scale);
        let digits = format!(
            "{:0width$}",
            self.unscaled.unsigned_abs(),
            width = scale + 1
        );
        let (whole, fraction) = digits.split_at(digits.len() - scale);
        if self.unscaled < 0 {
            f.write_str("-")?;
        }
        f.write_str(whole)?;
        if scale > 0 {
            write!(f, ".{fraction}")?;
        }
        Ok(())
    }
}

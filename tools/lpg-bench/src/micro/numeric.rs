//! Numeric micro-benchmarks (rmp #599): arithmetic, comparison, casts and
//! type tests of INT256, DECIMAL, FLOAT128 and FLOAT256, with INT64 and
//! FLOAT64 beside them for reference, through `lpg::bench::value`.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `numeric.arith` | `a op b`, `op:add`, `sub`, `mul` or `div` | the result in decimal digits, computed here on text ([`digits`]) |
//! | `numeric.less` | `a < b` | the order of the digits as text |
//! | `numeric.cast` | `to:string`: number to text; `to:number`: text to number | the nearest FLOAT64 of the number, read from the text by the standard library, and the number again after both casts; the digits themselves for an integer and a decimal |
//! | `numeric.typed` | `v IS TYPED` the type, for its own values and for strings by turns | every second value |
//!
//! `type:` is `int64`, `int256`, `decimal`, `float64`, `float128` or
//! `float256`. Every operand needs the width of its type and every result
//! is exact in it: the operands are integers below the type's precision (of
//! a decimal, scaled integers), and a division divides a product by one of
//! its factors. A batch cycles through [`CASES`] pairs of a fixed seed.

use std::cmp::Ordering;
use std::hint::black_box;

use lpg::bench::value::{Arith, Type, arith, less};
use lpg::{Decimal, Value};
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::{Bench, Cx, Done, OrFail, Params, expect_eq, fnv, wrong};
use crate::task::TaskError;

/// Pairs of operands in a cycle.
const CASES: usize = 1_024;
/// The scale of the decimal operands.
const SCALE: u16 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Of {
    Int64,
    Int256,
    Decimal,
    Float64,
    Float128,
    Float256,
}

const TYPES: [(&str, Of); 6] = [
    ("int64", Of::Int64),
    ("int256", Of::Int256),
    ("decimal", Of::Decimal),
    ("float64", Of::Float64),
    ("float128", Of::Float128),
    ("float256", Of::Float256),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Arith(Arith),
    Less,
    ToString,
    ToNumber,
    Typed,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "numeric.arith" => p
            .choice("op", &["add", "sub", "mul", "div"], "add")
            .map(|op| {
                Kind::Arith(match op {
                    "sub" => Arith::Sub,
                    "mul" => Arith::Mul,
                    "div" => Arith::Div,
                    _ => Arith::Add,
                })
            }),
        "numeric.less" => Ok(Kind::Less),
        "numeric.cast" => p.choice("to", &["string", "number"], "string").map(|to| {
            if to == "string" {
                Kind::ToString
            } else {
                Kind::ToNumber
            }
        }),
        "numeric.typed" => Ok(Kind::Typed),
        _ => return None,
    };
    Some(kind.and_then(|kind| {
        let of = p.choice("type", &TYPES.map(|t| t.0), "int64")?;
        let of = TYPES
            .iter()
            .find(|t| t.0 == of)
            .map(|t| t.1)
            .ok_or("no such type")?;
        Ok(Box::new(Numeric {
            kind,
            of,
            ty: of.ty(),
            pairs: Vec::new(),
            want: Vec::new(),
            trues: Vec::new(),
            at: 0,
        }) as Box<dyn Bench>)
    }))
}

/// Arithmetic on natural numbers in decimal digits, without a leading zero:
/// the reference of the results, which shares no code with lpg.
mod digits {
    use std::cmp::Ordering;

    fn trim(mut reversed: Vec<u8>) -> String {
        while reversed.len() > 1 && reversed.last() == Some(&0) {
            reversed.pop();
        }
        reversed
            .iter()
            .rev()
            .map(|d| char::from(b'0' + d))
            .collect()
    }

    fn reversed(a: &str) -> Vec<u8> {
        a.bytes().rev().map(|c| c - b'0').collect()
    }

    pub(super) fn cmp(a: &str, b: &str) -> Ordering {
        (a.len(), a).cmp(&(b.len(), b))
    }

    pub(super) fn add(a: &str, b: &str) -> String {
        let (a, b) = (reversed(a), reversed(b));
        let mut out = Vec::new();
        let mut carry = 0;
        for i in 0..a.len().max(b.len()) + 1 {
            let s = a.get(i).unwrap_or(&0) + b.get(i).unwrap_or(&0) + carry;
            out.push(s % 10);
            carry = s / 10;
        }
        trim(out)
    }

    /// `a - b`, for `a >= b`.
    pub(super) fn sub(a: &str, b: &str) -> String {
        let (a, b) = (reversed(a), reversed(b));
        let mut out = Vec::new();
        let mut borrow = 0;
        for (i, x) in a.iter().enumerate() {
            let y = b.get(i).unwrap_or(&0) + borrow;
            borrow = u8::from(*x < y);
            out.push(x + 10 * borrow - y);
        }
        trim(out)
    }

    pub(super) fn mul(a: &str, b: &str) -> String {
        let (a, b) = (reversed(a), reversed(b));
        let mut sums = vec![0u32; a.len() + b.len()];
        for (i, x) in a.iter().enumerate() {
            for (j, y) in b.iter().enumerate() {
                sums[i + j] += u32::from(*x) * u32::from(*y);
            }
        }
        let mut carry = 0;
        let mut out = Vec::new();
        for s in sums {
            let s = s + carry;
            out.push(u8::try_from(s % 10).unwrap_or(0));
            carry = s / 10;
        }
        trim(out)
    }
}

/// `digits` with a point before the last `scale` of them.
fn point(digits: &str, scale: usize) -> String {
    let all = format!("{digits:0>width$}", width = scale + 1);
    let (whole, part) = all.split_at(all.len() - scale);
    format!("{whole}.{part}")
}

impl Of {
    fn ty(self) -> Type {
        match self {
            Of::Int64 => Type::int(64),
            Of::Int256 => Type::int(256),
            Of::Decimal => Type::decimal(38, SCALE),
            Of::Float64 => Type::float(64),
            Of::Float128 => Type::float(128),
            Of::Float256 => Type::float(256),
        }
    }

    /// An operand's digits. `factor`: the product of two is exact.
    ///
    /// A FLOAT128 has 113 significant bits and a FLOAT256 237: an odd number
    /// above 2^53 needs more than FLOAT64, one above 2^113 more than
    /// FLOAT128.
    fn operand(self, rng: &mut ChaCha8Rng, factor: bool) -> String {
        let mut wide = |bits: u32| ((1u128 << bits) + rng.random_range(0..1u128 << (bits - 1))) | 1;
        match (self, factor) {
            (Of::Int64, true) => wide(30).to_string(),
            (Of::Int64, false) => wide(60).to_string(),
            (Of::Float64, true) => wide(25).to_string(),
            (Of::Float64, false) => wide(50).to_string(),
            (Of::Decimal, true) => wide(60).to_string(),
            (Of::Decimal, false) => wide(110).to_string(),
            (Of::Float128, true) => wide(55).to_string(),
            (Of::Float128, false) => wide(110).to_string(),
            (Of::Float256, true) => wide(116).to_string(),
            (Of::Float256, false) => wide(120).to_string(),
            (Of::Int256, true) => wide(120).to_string(),
            (Of::Int256, false) => digits::mul(&wide(125).to_string(), &wide(120).to_string()),
        }
    }

    /// The value that `digits` write, of a decimal with `scale` of them
    /// after the point. Built without a cast.
    fn value(self, digits: &str, scale: u16) -> Result<Value, TaskError> {
        let v = match self {
            Of::Int64 => digits.parse().ok().map(Value::Int),
            Of::Int256 => Value::integer(digits),
            Of::Decimal => digits
                .parse()
                .ok()
                .and_then(|n| Decimal::new(n, scale))
                .map(Value::from),
            Of::Float64 => digits.parse().ok().map(Value::Float),
            Of::Float128 => Value::float128(digits),
            Of::Float256 => Value::float256(digits),
        };
        v.ok_or_else(|| wrong(format!("{digits} is not a value of {self:?}")))
    }

    /// The text of `digits` in a cast to a number.
    fn text(self, digits: &str) -> String {
        if self == Of::Decimal {
            point(digits, usize::from(SCALE))
        } else {
            digits.to_owned()
        }
    }
}

/// Whether two numbers are the same one: decimals whatever their scales.
fn same(a: &Value, b: &Value) -> bool {
    fn decimal(v: &Value) -> Option<(i128, u16)> {
        let Value::Numeric(n) = v else { return None };
        let d = n.as_decimal()?;
        let (mut n, mut scale) = (d.unscaled(), d.scale());
        while scale > 0 && n % 10 == 0 {
            (n, scale) = (n / 10, scale - 1);
        }
        Some((n, scale))
    }
    match (decimal(a), decimal(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

struct Numeric {
    kind: Kind,
    of: Of,
    ty: Type,
    /// The operands of each case; the second is unused by a cast.
    pairs: Vec<(Value, Value)>,
    /// The result of each case, checked in `prepare`; of `less` and
    /// `typed`, in `trues`.
    want: Vec<Value>,
    trues: Vec<bool>,
    at: usize,
}

impl Numeric {
    /// Runs case `i`.
    fn step(&self, i: usize) -> Result<Value, TaskError> {
        let (a, b) = &self.pairs[i];
        match self.kind {
            Kind::Arith(op) => arith(op, black_box(a), black_box(b)).or_fail("arithmetic"),
            Kind::Less => Ok(Value::Bool(less(black_box(a), black_box(b)))),
            Kind::ToString => Type::string().cast(black_box(a).clone()).or_fail("cast"),
            Kind::ToNumber => self.ty.cast(black_box(a).clone()).or_fail("cast"),
            Kind::Typed => Ok(Value::Bool(self.ty.holds(black_box(a)))),
        }
    }

    /// The operands and the result of one case, computed from digits.
    fn case(&self, rng: &mut ChaCha8Rng, i: usize) -> Result<(Value, Value, Value), TaskError> {
        let of = self.of;
        let factors = matches!(self.kind, Kind::Arith(Arith::Mul | Arith::Div));
        let (a, b) = (of.operand(rng, factors), of.operand(rng, factors));
        let num = |d: &str| of.value(d, SCALE);
        Ok(match self.kind {
            Kind::Arith(Arith::Add) => (num(&a)?, num(&b)?, num(&digits::add(&a, &b))?),
            Kind::Arith(Arith::Sub) => {
                let (a, b) = match digits::cmp(&a, &b) {
                    Ordering::Less => (b, a),
                    _ => (a, b),
                };
                (num(&a)?, num(&b)?, num(&digits::sub(&a, &b))?)
            }
            Kind::Arith(Arith::Mul) => {
                let want = of.value(&digits::mul(&a, &b), 2 * SCALE)?;
                (num(&a)?, num(&b)?, want)
            }
            Kind::Arith(Arith::Div) => {
                let product = of.value(&digits::mul(&a, &b), 2 * SCALE)?;
                (product, num(&b)?, num(&a)?)
            }
            Kind::Less => {
                let want = digits::cmp(&a, &b) == Ordering::Less;
                (num(&a)?, num(&b)?, Value::Bool(want))
            }
            Kind::ToString | Kind::ToNumber => {
                let text = of.text(&a);
                let v = num(&a)?;
                let written = Type::string().cast(v.clone()).or_fail("cast to a string")?;
                let Value::String(s) = &written else {
                    return Err(wrong(format!("{v:?} is cast to {written:?}")));
                };
                // An integer and a decimal have one text; a float has the
                // shortest one that reads back as it.
                if matches!(of, Of::Int64 | Of::Int256 | Of::Decimal) {
                    expect_eq("text of the number", &**s, text.as_str())?;
                }
                let near = |t: &str| t.parse::<f64>().or_fail("a number of the standard library");
                expect_eq("nearest FLOAT64 of the text", near(s)?, near(&text)?)?;
                let back = self.ty.cast(written.clone()).or_fail("cast to a number")?;
                if !same(&back, &v) {
                    return Err(wrong(format!("{s} is cast back to {back:?}")));
                }
                if self.kind == Kind::ToString {
                    (v, Value::Null, written)
                } else {
                    (Value::string(&text), Value::Null, v)
                }
            }
            Kind::Typed => {
                let own = i.is_multiple_of(2);
                let v = if own { num(&a)? } else { Value::string(&a) };
                (v, Value::Null, Value::Bool(own))
            }
        })
    }
}

impl Bench for Numeric {
    /// A batch reads the cases; the cursor is the only state it moves, and
    /// `prepare` leaves it at 0.
    fn reusable(&self) -> bool {
        true
    }

    fn rewind(&mut self) {
        self.at = 0;
    }

    fn prepare(&mut self, _: &Cx<'_>) -> Result<String, TaskError> {
        let mut rng = ChaCha8Rng::seed_from_u64(599);
        let mut all = String::new();
        for i in 0..CASES {
            let (a, b, want) = self.case(&mut rng, i)?;
            self.pairs.push((a, b));
            let got = self.step(i)?;
            if !same(&got, &want) {
                return Err(wrong(format!(
                    "case {i}, {:?}: {got:?}, not {want:?}",
                    self.pairs[i]
                )));
            }
            all.push_str(&format!("{got:?};"));
            self.trues.push(want == Value::Bool(true));
            self.want.push(got);
        }
        Ok(format!(
            "{CASES} results as computed on decimal digits, digest {:016x}",
            fnv(all.as_bytes())
        ))
    }

    fn run(&mut self, _: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let mut right = 0u64;
        for _ in 0..batch {
            let i = self.at;
            self.at = (self.at + 1) % CASES;
            let got = self.step(i)?;
            right += u64::from(match self.kind {
                Kind::Less | Kind::Typed => got == Value::Bool(self.trues[i]),
                // The whole comparison would be part of the time: only that
                // there is a value here, and all of them after the batch.
                _ => !matches!(got, Value::Null),
            });
            black_box(got);
        }
        Ok(Done {
            ops: batch,
            result: right,
        })
    }

    fn after(&mut self, _: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq("results", done.result, batch)?;
        for i in 0..CASES {
            let got = self.step(i)?;
            if got != self.want[i] {
                return Err(wrong(format!("case {i}: {got:?}, not {:?}", self.want[i])));
            }
        }
        Ok(())
    }
}

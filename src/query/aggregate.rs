//! Aggregate accumulators (rmp #42, used by the aggregation operator of
//! #45): `COUNT(*)`, `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, `STDDEV_SAMP`,
//! `STDDEV_POP`, each with or without `DISTINCT`.
//!
//! * NULL inputs are ignored, with the warning 01G11 ([`AggKind::skips`]);
//!   an empty input gives 0 for the counts and NULL for the others.
//! * `COUNT` is `INT64` (ID059). `SUM` of `INT64` values is `INT64` and
//!   widens to `FLOAT64` when the total leaves the `INT64` range (ID095,
//!   Neo4j `overflowSafeAdd`); with a `FLOAT64` input it is `FLOAT64`
//!   (ID097). `AVG` and the standard deviations of numbers are `FLOAT64`
//!   (ID096, ID098). With a decimal among exact inputs, `SUM` and `AVG` are
//!   DECIMAL, `AVG` with 6 more digits of scale if 38 digits allow it; with
//!   an integer beyond `INT64`, `SUM` is exact; with a FLOAT128 or FLOAT256
//!   input both have that type. An exact total is checked when it is
//!   complete: 22003 when no type holds it. Infinities and NaN propagate
//!   (GA01).
//! * `SUM` of durations adds their components, in range at every step.
//!   `AVG` of durations keeps the running mean of each component and
//!   carries the fractions to the smaller units at the end
//!   ([`IsoDuration::from_mean`]), as Neo4j does (rmp #451). Durations and
//!   numbers do not mix, and a standard deviation takes numbers alone.
//! * `MIN` and `MAX` take the total order ([`total_cmp`]) over the
//!   non-null values.
//! * `DISTINCT` keeps the values whose order keys ([`key::encode`]) differ:
//!   equal values, such as 1 and 1.0, have equal keys.
//!
//! * `COLLECT_LIST` (GF10, rmp #202) is the list of the non-null inputs
//!   in input order, with `DISTINCT` the first input of each distinct
//!   value; an empty input gives the empty list (Neo4j's and Memgraph's
//!   `collect()`, orientation only). Each element's size is asked of the
//!   aggregation's workspace before it is added ([`Accumulator::growth`]).
//!
//! * `PERCENTILE_CONT` and `PERCENTILE_DISC` (GF11, rmp #563) take pairs
//!   `[x, p]`: `p`, from 0 to 1, is the same in every row of the group. Over
//!   the `n` non-null `x` in ascending order, CONT is the value at rank
//!   `p·(n − 1)`, interpolated between its two neighbours, a `FLOAT64`; DISC
//!   is the first value whose share of the rows up to it is at least `p`, as
//!   it is stored (ID099; Neo4j's `percentileCont` and `percentileDisc`,
//!   orientation only). The rank is computed from the exact number `p`, a
//!   decimal or the binary value of a float, never in FLOAT64: DISC of 0.28
//!   over 25 values is the seventh. They need the values in order: the accumulator keeps
//!   them, or a spilling aggregation sorts them and feeds them by rank
//!   ([`Accumulator::feed`]).
//!
//! The accumulator shape (one state per function, `update` then
//! `finish`) is that of Grafeo @ `3c23dbe`
//! `crates/grafeo-core/src/execution/operators/accumulator.rs`, studied
//! only.
//!
//! **Size** (rmp #674). An accumulator takes 16 bytes, and nothing else while
//! it counts rows or adds up INT64 or FLOAT64 values: an aggregation may have
//! a million groups. What a function needs besides is allocated when it needs
//! it, and [`Accumulator::growth`] says what that takes. PostgreSQL likewise
//! keeps a transition value that fits a word in the group itself (R-PG @
//! `9d8a5ab` `src/include/executor/nodeAgg.h` `AggStatePerGroupData`,
//! studied).
//!
//! **State encoding** (rmp #90; TS-20 Aggregation spill). A spilling
//! aggregation writes each group's accumulators as a continuation state
//! ([`Accumulator::encode_state`]) and resumes them later
//! ([`Accumulator::decode_state`]), bit for bit: the function, the
//! `DISTINCT` flag, the count, the `SUM` total, the floats of `AVG` and
//! the standard deviations as their bits, the `MIN`/`MAX` value and the
//! `COLLECT_LIST` elements (as one list) in the row codec. The set of distinct keys is not part of the state: the
//! operator writes its keys separately ([`Accumulator::distinct_keys`])
//! and later feeds only new values ([`Accumulator::update_deduped`]).

use num_bigint::{BigInt, BigUint};

use super::expr::{ArithOp, as_f64, invalid_type, out_of_range, type_name};
use super::functions::{duration, interval_overflow};
use super::groups::{Growth, Keys, allocated, grow_list, heap_bytes, list_growth};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::numeric::{self, Exact, Operand};
use crate::types::record::{Built, TooLarge, decode_value, encode_value, value_built};
use crate::types::wide_float::{self, Format, Rounded};
use crate::types::{Group, IsoDuration, Value, key, total_cmp};

/// An aggregate function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AggKind {
    CountStar,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    StddevSamp,
    StddevPop,
    CollectList,
    PercentileCont,
    PercentileDisc,
}

impl AggKind {
    /// Every function, in the order of its state code.
    const ALL: [AggKind; 11] = [
        AggKind::CountStar,
        AggKind::Count,
        AggKind::Sum,
        AggKind::Avg,
        AggKind::Min,
        AggKind::Max,
        AggKind::StddevSamp,
        AggKind::StddevPop,
        AggKind::CollectList,
        AggKind::PercentileCont,
        AggKind::PercentileDisc,
    ];

    /// The code of the function in a state encoding.
    fn code(self) -> u8 {
        AggKind::ALL
            .iter()
            .position(|k| *k == self)
            .map_or(0, |i| i as u8)
    }

    /// Whether the function with `distinct` keeps a set of distinct keys:
    /// `COUNT(*)` ignores `DISTINCT`.
    pub(crate) fn dedupes(self, distinct: bool) -> bool {
        distinct && self != AggKind::CountStar
    }

    /// Whether the function ignores the input `v` because it is NULL (01G11):
    /// for a percentile, the value of the pair. `COUNT(*)` counts rows.
    pub(crate) fn skips(self, v: &Value) -> bool {
        self != AggKind::CountStar
            && match v {
                Value::Null => true,
                Value::List(pair) if self.ranks() => pair.first().is_some_and(Value::is_null),
                _ => false,
            }
    }

    /// Whether the function reads its inputs in order: a percentile.
    pub(crate) fn ranks(self) -> bool {
        matches!(self, AggKind::PercentileCont | AggKind::PercentileDisc)
    }

    /// Whether a spilling aggregation sorts the inputs of the function apart
    /// from the rows.
    pub(crate) fn apart(self, distinct: bool) -> bool {
        self.dedupes(distinct) || self.ranks()
    }

    /// The percentile `p` and the value of an input pair of a percentile,
    /// `None` for a NULL value.
    ///
    /// # Errors
    ///
    /// 22G03 for a value or a `p` that is not a number; 22004 for a NULL `p`;
    /// 22003 for one outside 0 to 1.
    pub(crate) fn ranked(self, pair: &Value) -> Result<(&Value, Option<&Value>), Error> {
        let Value::List(pair) = pair else {
            return Err(super::expr::internal("the input of a percentile"));
        };
        let [x, p] = &**pair else {
            return Err(super::expr::internal("the input of a percentile"));
        };
        let wrong = |v: &Value| invalid_type(&format!("{self:?} of {}", type_name(v)));
        if p.is_null() {
            return Err(Error::new(
                codes::C22004,
                "null value not allowed: the percentile is NULL",
            ));
        }
        if p.group() != Group::Number {
            return Err(wrong(p));
        }
        let inside = match p {
            Value::Float(p) => (0.0..=1.0).contains(p),
            Value::Int(p) => (0..=1).contains(p),
            // Not as FLOAT64, which a number just above 1 rounds to.
            p => numeric::cmp(p, &Value::Int(0)).is_ge() && numeric::cmp(p, &Value::Int(1)).is_le(),
        };
        if !inside {
            return Err(Error::new(
                codes::C22003,
                "numeric value out of range: a percentile is from 0 to 1",
            ));
        }
        if x.is_null() {
            return Ok((p, None));
        }
        if x.group() != Group::Number {
            return Err(wrong(x));
        }
        Ok((p, Some(x)))
    }

    /// The two ranks, from 0, of the `n` ordered values that the percentile
    /// `p` reads, and the weight of the second. The ranks are those of the
    /// exact number `p`: a product in FLOAT64 passes a whole rank, as
    /// `0.28 × 25` does, and names the value after it.
    fn between(self, p: &Value, n: u64) -> (u64, u64, f64) {
        let last = n.saturating_sub(1);
        let (num, den) = share(p);
        if self == AggKind::PercentileDisc {
            // The least i for which (i + 1) / n is not below p.
            let count = (num * n + &den - 1u8) / den;
            let i = u64::try_from(count)
                .unwrap_or(n)
                .saturating_sub(1)
                .min(last);
            return (i, i, 0.0);
        }
        let at = num * last;
        let low = u64::try_from(&at / &den).unwrap_or(last).min(last);
        let rest = at % &den;
        if rest == BigUint::ZERO {
            return (low, low, 0.0);
        }
        let weight = match wide_float::round(false, &rest, &den, 0, Format::B64) {
            Rounded::Finite(w) => w.to_f64(),
            // Below every FLOAT64.
            _ => 0.0,
        };
        (low, (low + 1).min(last), weight)
    }
}

/// The percentile `p`, a number from 0 to 1, as a numerator and a
/// denominator.
fn share(p: &Value) -> (BigUint, BigUint) {
    let one = || BigUint::from(1u8);
    if let Some(x) = Exact::of(p) {
        let den = BigUint::from(10u8).pow(x.scale.into());
        return (x.n.into_parts().1, den);
    }
    match Operand::of(p, Format::B256) {
        Operand::Finite(w) if w.exp() < 0 => (w.sig().clone(), one() << w.exp().unsigned_abs()),
        Operand::Finite(_) => (one(), one()),
        Operand::Special(_) => (BigUint::ZERO, one()),
    }
}

/// Whether two percentiles are one number, of whatever types.
pub(crate) fn same_percentile(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(a), Value::Float(b)) => a == b,
        _ => numeric::cmp(a, b).is_eq(),
    }
}

/// The error of a percentile that is not the same in every row of its group.
pub(crate) fn varying_percentile() -> Error {
    Error::new(
        codes::C22000,
        "data exception: the percentile is not the same in every row of its group",
    )
}

/// What a percentile reads of the ordered values fed to it.
#[derive(Debug, Clone)]
struct Ranked {
    low: u64,
    high: u64,
    weight: f64,
    values: [Value; 2],
}

/// The value `weight` of the way from `low` to `high`, for `PERCENTILE_CONT`.
fn interpolate(low: &Value, high: &Value, weight: f64) -> Value {
    let (a, b) = (as_f64(low), as_f64(high));
    if weight == 0.0 || a == b {
        return Value::Float(a);
    }
    Value::Float(a * (1.0 - weight) + b * weight)
}

impl AggKind {
    /// The percentile over the two values that [`AggKind::between`] names.
    fn percentile(self, low: &Value, high: &Value, weight: f64) -> Value {
        if self == AggKind::PercentileDisc {
            low.clone()
        } else {
            interpolate(low, high, weight)
        }
    }
}

/// The running total of `SUM` and `AVG`, or the running mean of `AVG` of
/// durations.
#[derive(Debug, Clone)]
pub(crate) enum Total {
    Empty,
    Int(i64),
    /// INT64 values whose total left INT64: the exact total, for a wider
    /// value that may follow, and the FLOAT64 that the total is without one
    /// (ID095).
    Over(Box<(i128, f64)>),
    /// Exact values, one of them a decimal or wider than INT64: the total,
    /// of any size until the end, so that the order of the inputs does not
    /// decide whether it fits.
    Exact(Box<Exact>),
    Float(f64),
    /// Numbers of which the widest is a float of this format, wider than
    /// FLOAT64.
    Wide(Box<(Value, Format)>),
    Duration(Box<IsoDuration>),
    /// Of `AVG`: the means of [`IsoDuration::as_floats`].
    Mean(Box<[f64; 4]>),
}

/// The running state of one aggregate over one group.
#[derive(Debug, Clone)]
pub(crate) enum Accumulator {
    /// `COUNT(*)`: the rows.
    Rows(i64),
    /// `COUNT`: the values.
    Count(i64),
    /// `SUM`.
    Sum(Total),
    /// `MIN`: the least value.
    Min(Option<Box<Value>>),
    /// `MAX`: the greatest value.
    Max(Option<Box<Value>>),
    /// `AVG` and the standard deviations.
    Moments(Box<Moments>),
    /// `COLLECT_LIST` and the percentiles.
    Items(Box<Items>),
    /// Any of the others with `DISTINCT`.
    Distinct(Box<Distinct>),
}

const _: () = assert!(size_of::<Accumulator>() == 16);

/// The state of `AVG` and of the standard deviations.
#[derive(Debug, Clone)]
pub(crate) struct Moments {
    kind: AggKind,
    count: i64,
    /// Of `AVG`.
    total: Total,
    /// The sum of the numbers of `AVG`, and Welford's running mean and sum
    /// of squared deviations of the standard deviations.
    float_sum: f64,
    mean: f64,
    m2: f64,
}

/// The state of a function that keeps its values.
#[derive(Debug, Clone)]
pub(crate) struct Items {
    kind: AggKind,
    count: i64,
    /// The elements of `COLLECT_LIST`; the values of a percentile.
    items: Vec<Value>,
    /// The percentile, once a row gave it.
    p: Option<Value>,
    /// The values of a percentile fed in order.
    ranked: Option<Box<Ranked>>,
}

/// The keys of the values seen, and the state over them.
#[derive(Debug, Clone)]
pub(crate) struct Distinct {
    seen: Keys<0>,
    of: Accumulator,
}

/// The exact total of exact values; `None` for no value or one of floats.
fn exact_total(total: Total) -> Option<Exact> {
    let of = |n: BigInt| Exact {
        n,
        scale: 0,
        decimal: false,
    };
    match total {
        Total::Int(s) => Some(of(s.into())),
        Total::Over(s) => Some(of(s.0.into())),
        Total::Exact(e) => Some(*e),
        _ => None,
    }
}

/// The total after the float `v` of `format`.
fn add_float(total: Total, v: &Value, format: Format) -> Total {
    let narrow = match (&total, format) {
        (Total::Wide(..), _) => None,
        (Total::Empty, Format::B64) => Some(0.0),
        (Total::Int(s), Format::B64) => Some(*s as f64),
        (Total::Float(s), Format::B64) => Some(*s),
        (Total::Over(s), Format::B64) => Some(s.1),
        (Total::Exact(e), Format::B64) => Some(e.to_f64()),
        _ => None,
    };
    if let Some(s) = narrow {
        return Total::Float(s + as_f64(v));
    }
    let (before, format) = match total {
        Total::Wide(s) => (Some(s.0), s.1.max(format)),
        Total::Float(s) => (Some(Value::Float(s)), format),
        total => (exact_total(total).map(|e| e.rounded(format)), format),
    };
    match before {
        Some(s) => Total::Wide(Box::new((
            numeric::float_arith(ArithOp::Add, &s, v, format),
            format,
        ))),
        None => Total::Wide(Box::new((v.clone(), format))),
    }
}

impl Total {
    /// The total after `v`, for the function `kind`.
    fn add(self, kind: AggKind, v: &Value) -> Result<Total, Error> {
        Ok(match (self, v) {
            (Total::Empty, Value::Int(i)) => Total::Int(*i),
            (Total::Int(s), Value::Int(i)) => match s.checked_add(*i) {
                Some(t) => Total::Int(t),
                // ID095: the total widens to FLOAT64.
                None => Total::Over(Box::new((
                    i128::from(s) + i128::from(*i),
                    s as f64 + *i as f64,
                ))),
            },
            (Total::Over(mut s), Value::Int(i)) => {
                s.0 = s.0.saturating_add(i128::from(*i));
                s.1 += *i as f64;
                Total::Over(s)
            }
            (Total::Empty, Value::Duration(d)) => Total::Duration(Box::new(**d)),
            (Total::Duration(mut s), Value::Duration(d)) => {
                *s = s.checked_add(**d).ok_or_else(interval_overflow)?;
                Total::Duration(s)
            }
            (Total::Duration(_) | Total::Mean(_), _) => return Err(wrong(kind, v)),
            (total, v) => match (Exact::of(v), numeric::format(v)) {
                (Some(x), _) => match total {
                    Total::Float(s) => Total::Float(s + as_f64(v)),
                    Total::Wide(mut s) => {
                        s.0 = numeric::float_arith(ArithOp::Add, &s.0, v, s.1);
                        Total::Wide(s)
                    }
                    total => Total::Exact(Box::new(match exact_total(total) {
                        Some(s) => s.plus(&x),
                        None => x,
                    })),
                },
                (None, Some(format)) => add_float(total, v, format),
                (None, None) => return Err(wrong(kind, v)),
            },
        })
    }

    /// The bytes that adding `v` allocates and the total keeps.
    fn growth(&self, v: &Value) -> u64 {
        // The largest box of a total, with what a number of it holds.
        let boxed = allocated(size_of::<(i128, f64)>().max(size_of::<IsoDuration>()));
        match (self, v) {
            (Total::Exact(_) | Total::Wide(..), _) => 0,
            (_, Value::Numeric(_)) => boxed + allocated(numeric::BYTES),
            (Total::Empty, Value::Duration(_)) => boxed,
            (Total::Int(s), Value::Int(i)) if s.checked_add(*i).is_none() => boxed,
            _ => 0,
        }
    }
}

/// The error of a value that the function `kind` does not take.
fn wrong(kind: AggKind, v: &Value) -> Error {
    invalid_type(&format!("{kind:?} of {}", type_name(v)))
}

impl Moments {
    fn new(kind: AggKind) -> Moments {
        Moments {
            kind,
            count: 0,
            total: Total::Empty,
            float_sum: 0.0,
            mean: 0.0,
            m2: 0.0,
        }
    }

    fn add(&mut self, v: &Value) -> Result<(), Error> {
        self.count += 1;
        if self.kind == AggKind::Avg && matches!(v, Value::Duration(_)) {
            return self.mean_with(v);
        }
        let Some(x) = v.number() else {
            return Err(wrong(self.kind, v));
        };
        if self.kind == AggKind::Avg {
            self.total = std::mem::replace(&mut self.total, Total::Empty).add(self.kind, v)?;
        }
        let delta = x - self.mean;
        self.mean += delta / self.count as f64;
        self.m2 += delta * (x - self.mean);
        self.float_sum += x;
        Ok(())
    }

    /// Adds the duration `v`, which `count` includes, to the mean of `AVG`.
    /// The order of the inputs is part of the result: each step is rounded.
    fn mean_with(&mut self, v: &Value) -> Result<(), Error> {
        let Value::Duration(d) = v else {
            return Err(wrong(self.kind, v));
        };
        if self.count == 1 {
            // The first input.
            self.total = Total::Mean(Box::new([0.0; 4]));
        }
        let Total::Mean(mean) = &mut self.total else {
            return Err(wrong(self.kind, v));
        };
        for (m, x) in mean.iter_mut().zip(d.as_floats()) {
            *m += (x - *m) / self.count as f64;
        }
        Ok(())
    }

    fn finish(&self) -> Result<Value, Error> {
        Ok(match self.kind {
            _ if self.count == 0 => Value::Null,
            AggKind::StddevSamp if self.count < 2 => Value::Null,
            AggKind::StddevSamp => Value::Float((self.m2 / (self.count - 1) as f64).sqrt()),
            AggKind::StddevPop => Value::Float((self.m2 / self.count as f64).sqrt()),
            _ => match &self.total {
                Total::Mean(mean) => duration(IsoDuration::from_mean(**mean))?,
                Total::Exact(e) => e
                    .mean(self.count)
                    .ok_or_else(|| out_of_range("an AVG that no exact type holds"))?,
                Total::Wide(s) => {
                    numeric::float_arith(ArithOp::Div, &s.0, &Value::Int(self.count), s.1)
                }
                _ => Value::Float(self.float_sum / self.count as f64),
            },
        })
    }
}

impl Items {
    fn new(kind: AggKind) -> Items {
        Items {
            kind,
            count: 0,
            items: Vec::new(),
            p: None,
            ranked: None,
        }
    }

    fn finish(&self) -> Value {
        if self.kind == AggKind::CollectList {
            return Value::List(self.items.clone().into());
        }
        match (&self.ranked, &self.p) {
            _ if self.count == 0 => Value::Null,
            (Some(r), _) => self.kind.percentile(&r.values[0], &r.values[1], r.weight),
            (None, Some(p)) => {
                let mut sorted: Vec<&Value> = self.items.iter().collect();
                // Stable: of equal values, the first of the input is first.
                sorted.sort_by(|a, b| total_cmp(a, b));
                let (low, high, weight) = self.kind.between(p, sorted.len() as u64);
                self.kind
                    .percentile(sorted[low as usize], sorted[high as usize], weight)
            }
            (None, None) => Value::Null,
        }
    }
}

impl Accumulator {
    /// An empty accumulator.
    pub(crate) fn new(kind: AggKind, distinct: bool) -> Accumulator {
        if kind.dedupes(distinct) {
            return Accumulator::Distinct(Box::new(Distinct {
                seen: Keys::new(),
                of: Accumulator::new(kind, false),
            }));
        }
        match kind {
            AggKind::CountStar => Accumulator::Rows(0),
            AggKind::Count => Accumulator::Count(0),
            AggKind::Sum => Accumulator::Sum(Total::Empty),
            AggKind::Min => Accumulator::Min(None),
            AggKind::Max => Accumulator::Max(None),
            AggKind::Avg | AggKind::StddevSamp | AggKind::StddevPop => {
                Accumulator::Moments(Box::new(Moments::new(kind)))
            }
            AggKind::CollectList | AggKind::PercentileCont | AggKind::PercentileDisc => {
                Accumulator::Items(Box::new(Items::new(kind)))
            }
        }
    }

    /// The bytes that [`Accumulator::new`] allocates.
    pub(crate) fn new_bytes(kind: AggKind, distinct: bool) -> u64 {
        if kind.dedupes(distinct) {
            return allocated(size_of::<Distinct>()) + Accumulator::new_bytes(kind, false);
        }
        allocated(match kind {
            AggKind::Avg | AggKind::StddevSamp | AggKind::StddevPop => size_of::<Moments>(),
            AggKind::CollectList | AggKind::PercentileCont | AggKind::PercentileDisc => {
                size_of::<Items>()
            }
            _ => 0,
        })
    }

    /// The function.
    fn kind(&self) -> AggKind {
        match self {
            Accumulator::Rows(_) => AggKind::CountStar,
            Accumulator::Count(_) => AggKind::Count,
            Accumulator::Sum(_) => AggKind::Sum,
            Accumulator::Min(_) => AggKind::Min,
            Accumulator::Max(_) => AggKind::Max,
            Accumulator::Moments(m) => m.kind,
            Accumulator::Items(i) => i.kind,
            Accumulator::Distinct(d) => d.of.kind(),
        }
    }

    /// The accumulator over the values that `DISTINCT` keeps, itself without.
    fn inner(&self) -> &Accumulator {
        match self {
            Accumulator::Distinct(d) => &d.of,
            a => a,
        }
    }

    fn inner_mut(&mut self) -> &mut Accumulator {
        match self {
            Accumulator::Distinct(d) => &mut d.of,
            a => a,
        }
    }

    fn items(&self) -> Option<&Items> {
        match self.inner() {
            Accumulator::Items(i) => Some(i),
            _ => None,
        }
    }

    fn items_mut(&mut self) -> Option<&mut Items> {
        match self.inner_mut() {
            Accumulator::Items(i) => Some(i),
            _ => None,
        }
    }

    /// What [`Accumulator::update`] with `v` allocates (a new distinct key, a
    /// larger best value, room for one more element), and what it frees. The
    /// aggregation asks its workspace for it before the update, so it can
    /// switch to its sorted mode first (rmp #90).
    pub(crate) fn growth(&self, v: &Value) -> Growth {
        if v.is_null() || matches!(self, Accumulator::Rows(_) | Accumulator::Count(_)) {
            return Growth::default();
        }
        let mut grow = Growth::default();
        let v = match self.items() {
            Some(i) if i.kind.ranks() => match i.kind.ranked(v) {
                Ok((p, x)) => {
                    if i.p.is_none() {
                        grow = Growth::kept(heap_bytes(p));
                    }
                    let Some(x) = x else {
                        return grow;
                    };
                    x
                }
                // The update fails.
                Err(_) => return grow,
            },
            _ => v,
        };
        if let Accumulator::Distinct(d) = self {
            let k = encoded(v);
            if d.seen.get(&k).is_some() {
                return grow;
            }
            grow = grow.and(d.seen.growth(k.len()));
        }
        match self.inner() {
            Accumulator::Sum(total) => grow.and(Growth::kept(total.growth(v))),
            Accumulator::Moments(m) if m.kind == AggKind::Avg => {
                grow.and(Growth::kept(m.total.growth(v)))
            }
            best @ (Accumulator::Min(old) | Accumulator::Max(old)) if best.replaces(v) => match old
            {
                None => grow.and(Growth::kept(allocated(size_of::<Value>()) + heap_bytes(v))),
                Some(old) => grow.and(Growth::kept(heap_bytes(v).saturating_sub(heap_bytes(old)))),
            },
            Accumulator::Items(i) => grow
                .and(list_growth(&i.items))
                .and(Growth::kept(heap_bytes(v))),
            _ => grow,
        }
    }

    /// The bytes a `COLLECT_LIST` element `v` adds to the accumulator, 0
    /// for any other function and for NULL: what the sorted mode of the
    /// aggregation charges per element (rmp #202).
    pub(crate) fn list_growth(&self, v: &Value) -> u64 {
        if self.kind() == AggKind::CollectList && !v.is_null() {
            super::exec::value_bytes(v) as u64
        } else {
            0
        }
    }

    /// The bytes by which `v` changes the best value of `MIN` or `MAX`, 0
    /// for any other function: what the sorted mode of the aggregation
    /// charges. Negative when a smaller value replaces it, or a group whose
    /// best value changes size at each row would add up every growth.
    pub(crate) fn best_change(&self, v: &Value) -> i64 {
        let best = self.inner();
        let (Accumulator::Min(old) | Accumulator::Max(old)) = best else {
            return 0;
        };
        if v.is_null() || !best.replaces(v) {
            return 0;
        }
        let size = |x: &Value| super::exec::value_bytes(x) as i64;
        size(v) - old.as_deref().map_or(0, size)
    }

    /// The bytes of the vector of `COLLECT_LIST`'s elements, 0 for any other
    /// function: what [`Accumulator::finish`] copies.
    pub(crate) fn collected_bytes(&self) -> u64 {
        match self.items() {
            Some(i) if i.kind == AggKind::CollectList => size_of_val(&*i.items) as u64,
            _ => 0,
        }
    }

    /// The bytes that [`Accumulator::finish`] sorts the values of a
    /// percentile in, 0 for any other function.
    pub(crate) fn ranking_bytes(&self) -> u64 {
        match self.items() {
            // The references, and the buffer of a stable sort.
            Some(i) if i.kind.ranks() => (2 * size_of::<&Value>() * i.items.len()) as u64,
            _ => 0,
        }
    }

    /// The percentile and the values of a percentile kept so far, in input
    /// order: what a spilling aggregation sorts itself. There are no values
    /// when every one was null.
    pub(crate) fn unranked(&self) -> Option<(&Value, &[Value])> {
        let i = self.items()?;
        i.p.as_ref().map(|p| (p, &*i.items))
    }

    /// Begins to feed the percentile `p` its `n` values in order.
    pub(crate) fn rank(&mut self, p: &Value, n: u64) {
        if let Some(i) = self.items_mut() {
            let (low, high, weight) = i.kind.between(p, n);
            i.count = i64::try_from(n).unwrap_or(i64::MAX);
            i.ranked = Some(Box::new(Ranked {
                low,
                high,
                weight,
                values: [Value::Null, Value::Null],
            }));
        }
    }

    /// Whether the percentile reads the value of rank `i`, from 0.
    pub(crate) fn wants(&self, i: u64) -> bool {
        self.items()
            .and_then(|s| s.ranked.as_ref())
            .is_some_and(|r| i == r.low || i == r.high)
    }

    /// Feeds the percentile the value of rank `i`, from 0.
    pub(crate) fn feed(&mut self, i: u64, v: &Value) {
        if let Some(r) = self.items_mut().and_then(|s| s.ranked.as_mut()) {
            if i == r.low {
                r.values[0] = v.clone();
            }
            if i == r.high {
                r.values[1] = v.clone();
            }
        }
    }

    /// Whether `v` replaces the best value of `MIN` or `MAX`.
    fn replaces(&self, v: &Value) -> bool {
        match self {
            Accumulator::Min(None) | Accumulator::Max(None) => true,
            Accumulator::Min(Some(best)) => total_cmp(v, best).is_lt(),
            Accumulator::Max(Some(best)) => total_cmp(v, best).is_gt(),
            _ => false,
        }
    }

    /// Adds one input value (for `COUNT(*)`, any value: a row).
    ///
    /// # Errors
    ///
    /// 22G03 for a value the function does not take; 22015 for a duration
    /// total that overflows.
    pub(crate) fn update(&mut self, v: &Value) -> Result<(), Error> {
        if let Accumulator::Rows(n) = self {
            *n += 1;
            return Ok(());
        }
        if v.is_null() {
            return Ok(());
        }
        let v = match self.items_mut() {
            Some(i) if i.kind.ranks() => {
                let (p, x) = i.kind.ranked(v)?;
                match &i.p {
                    None => i.p = Some(p.clone()),
                    Some(q) if same_percentile(q, p) => {}
                    Some(_) => return Err(varying_percentile()),
                }
                let Some(x) = x else {
                    return Ok(());
                };
                x
            }
            _ => v,
        };
        if let Accumulator::Distinct(d) = self {
            let k = encoded(v);
            if d.seen.get(&k).is_some() {
                return Ok(());
            }
            d.seen.add(&k, []);
        }
        self.apply(v)
    }

    /// Adds one input value known to be new to a `DISTINCT` accumulator:
    /// as [`Accumulator::update`], without the set of distinct keys (a
    /// spilling aggregation removes the duplicates by sorting, rmp #90).
    ///
    /// # Errors
    ///
    /// As [`Accumulator::update`].
    pub(crate) fn update_deduped(&mut self, v: &Value) -> Result<(), Error> {
        if v.is_null() && !matches!(self, Accumulator::Rows(_)) {
            return Ok(());
        }
        self.apply(v)
    }

    /// The keys of the distinct values seen so far, empty without
    /// `DISTINCT`.
    pub(crate) fn distinct_keys(&self) -> impl Iterator<Item = &[u8]> {
        let seen = match self {
            Accumulator::Distinct(d) => Some(&d.seen),
            _ => None,
        };
        seen.into_iter().flat_map(|s| s.iter().map(|(_, k)| k))
    }

    /// Appends the state of the accumulator (module documentation): every
    /// field but the set of distinct keys, integers little-endian, floats
    /// as their bits. One that the function does not have is 0 or absent.
    ///
    /// # Errors
    ///
    /// As [`encode_value`], for the `MIN`/`MAX` value.
    pub(crate) fn encode_state(&self, out: &mut Vec<u8>) -> Result<(), TooLarge> {
        const NO_TOTAL: &Total = &Total::Empty;
        out.push(self.kind().code());
        out.push(u8::from(matches!(self, Accumulator::Distinct(_))));
        let (count, total, floats, best) = match self.inner() {
            Accumulator::Rows(n) | Accumulator::Count(n) => (*n, NO_TOTAL, [0.0; 3], None),
            Accumulator::Sum(total) => (0, total, [0.0; 3], None),
            Accumulator::Min(best) | Accumulator::Max(best) => {
                (0, NO_TOTAL, [0.0; 3], best.as_deref())
            }
            Accumulator::Moments(m) => (m.count, &m.total, [m.float_sum, m.mean, m.m2], None),
            Accumulator::Items(i) => (i.count, NO_TOTAL, [0.0; 3], None),
            Accumulator::Distinct(_) => (0, NO_TOTAL, [0.0; 3], None),
        };
        out.extend_from_slice(&count.to_le_bytes());
        match total {
            Total::Empty => out.push(0),
            Total::Int(i) => {
                out.push(1);
                out.extend_from_slice(&i.to_le_bytes());
            }
            Total::Float(f) => {
                out.push(2);
                out.extend_from_slice(&f.to_bits().to_le_bytes());
            }
            Total::Over(s) => {
                out.push(5);
                out.extend_from_slice(&s.0.to_le_bytes());
                out.extend_from_slice(&s.1.to_bits().to_le_bytes());
            }
            Total::Exact(e) => {
                out.push(6);
                out.push(u8::from(e.decimal));
                out.extend_from_slice(&e.scale.to_le_bytes());
                let digits = e.n.to_signed_bytes_le();
                out.extend_from_slice(&(digits.len() as u32).to_le_bytes());
                out.extend_from_slice(&digits);
            }
            Total::Wide(s) => {
                out.push(7);
                out.push(u8::from(s.1 == Format::B256));
                encode_value(&s.0, out)?;
            }
            Total::Duration(d) => {
                out.push(3);
                for n in [d.months(), d.days(), d.seconds(), d.nanos().into()] {
                    out.extend_from_slice(&n.to_le_bytes());
                }
            }
            Total::Mean(mean) => {
                out.push(4);
                for f in mean.iter() {
                    out.extend_from_slice(&f.to_bits().to_le_bytes());
                }
            }
        }
        for f in floats {
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        match best {
            None => out.push(0),
            Some(v) => {
                out.push(1);
                encode_value(v, out)?;
            }
        }
        if let Some(i) = self.items()
            && i.kind == AggKind::CollectList
        {
            encode_value(&Value::List(i.items.clone().into()), out)?;
        }
        Ok(())
    }

    /// Decodes a state [`Accumulator::encode_state`] wrote at the start of
    /// `b`, and returns it with the bytes it took; a `DISTINCT`
    /// accumulator comes back with an empty set. `None` for malformed
    /// bytes.
    pub(crate) fn decode_state(b: &[u8]) -> Option<(Accumulator, usize)> {
        let mut at = 0usize;
        macro_rules! take {
            ($n:expr) => {{
                let s = b.get(at..at.checked_add($n)?);
                at += $n;
                s
            }};
        }
        let word = |s: &[u8]| -> Option<[u8; 8]> { s.try_into().ok() };
        let kind = *AggKind::ALL.get(usize::from(take!(1)?[0]))?;
        let distinct = match take!(1)?[0] {
            0 => false,
            1 => true,
            _ => return None,
        };
        let count = i64::from_le_bytes(word(take!(8)?)?);
        let total = match take!(1)?[0] {
            5 => {
                let n = i128::from_le_bytes(take!(16)?.try_into().ok()?);
                let f = f64::from_bits(u64::from_le_bytes(word(take!(8)?)?));
                Total::Over(Box::new((n, f)))
            }
            6 => {
                let decimal = take!(1)?[0] == 1;
                let scale = u16::from_le_bytes(take!(2)?.try_into().ok()?);
                let digits = u32::from_le_bytes(take!(4)?.try_into().ok()?);
                let n = BigInt::from_signed_bytes_le(take!(usize::try_from(digits).ok()?)?);
                Total::Exact(Box::new(Exact { n, scale, decimal }))
            }
            7 => {
                let format = match take!(1)?[0] {
                    0 => Format::B128,
                    1 => Format::B256,
                    _ => return None,
                };
                let (v, n) = decode_value(b.get(at..)?)?;
                at += n;
                Total::Wide(Box::new((v, format)))
            }
            0 => Total::Empty,
            1 => Total::Int(i64::from_le_bytes(word(take!(8)?)?)),
            2 => Total::Float(f64::from_bits(u64::from_le_bytes(word(take!(8)?)?))),
            tag @ (3 | 4) => {
                let mut words = [[0; 8]; 4];
                for w in &mut words {
                    *w = word(take!(8)?)?;
                }
                if tag == 4 {
                    Total::Mean(Box::new(words.map(f64::from_le_bytes)))
                } else {
                    let [months, days, seconds, nanos] = words.map(i64::from_le_bytes);
                    let nanos = u32::try_from(nanos).ok()?;
                    let d = IsoDuration::stored(months, days, seconds, nanos)?;
                    Total::Duration(Box::new(d))
                }
            }
            _ => return None,
        };
        let mut floats = [0.0f64; 3];
        for f in &mut floats {
            *f = f64::from_bits(u64::from_le_bytes(word(take!(8)?)?));
        }
        let has_best = take!(1)?[0];
        let best = match has_best {
            0 => None,
            1 => {
                let (v, n) = decode_value(b.get(at..)?)?;
                at += n;
                Some(v)
            }
            _ => return None,
        };
        let items = if kind == AggKind::CollectList {
            let (v, n) = decode_value(b.get(at..)?)?;
            at += n;
            match v {
                Value::List(l) => l.to_vec(),
                _ => return None,
            }
        } else {
            Vec::new()
        };
        let mut acc = Accumulator::new(kind, distinct);
        match acc.inner_mut() {
            Accumulator::Rows(n) | Accumulator::Count(n) => *n = count,
            Accumulator::Sum(t) => *t = total,
            Accumulator::Min(b) | Accumulator::Max(b) => *b = best.map(Box::new),
            Accumulator::Moments(m) => {
                m.count = count;
                m.total = total;
                [m.float_sum, m.mean, m.m2] = floats;
            }
            Accumulator::Items(i) => {
                i.count = count;
                i.items = items;
            }
            Accumulator::Distinct(_) => return None,
        }
        Some((acc, at))
    }

    /// What [`Accumulator::decode_state`] builds from the start of `b`,
    /// without building it. `None` only for bytes it refuses.
    pub(crate) fn state_built(b: &[u8]) -> Option<Built> {
        let kind = *AggKind::ALL.get(usize::from(*b.first()?))?;
        // The function, the flag and the count, then the total and its tag.
        let mut all = Built::default();
        let total = match *b.get(10)? {
            0 => 0,
            3 | 4 => 32,
            5 => 24,
            6 => {
                let digits = u32::from_le_bytes(b.get(14..18)?.try_into().ok()?);
                all.bytes += numeric::BYTES as u64;
                7 + usize::try_from(digits).ok()?
            }
            7 => {
                let (s, n) = value_built(b.get(12..)?)?;
                all.bytes += s.bytes;
                1 + n
            }
            _ => 8,
        };
        // The three floats.
        let mut at = 11 + total + 24;
        let has_best = *b.get(at)? != 0;
        at += 1;
        for present in [has_best, kind == AggKind::CollectList] {
            if present {
                let (s, n) = value_built(b.get(at..)?)?;
                at += n;
                all.bytes += s.bytes;
                all.copied += s.copied;
            }
        }
        Some(all)
    }

    /// Applies one input value that the `DISTINCT` set, if any, accepted,
    /// not null but for `COUNT(*)`.
    fn apply(&mut self, v: &Value) -> Result<(), Error> {
        match self {
            Accumulator::Rows(n) | Accumulator::Count(n) => *n += 1,
            Accumulator::Sum(total) => {
                *total = std::mem::replace(total, Total::Empty).add(AggKind::Sum, v)?;
            }
            Accumulator::Min(_) | Accumulator::Max(_) => {
                if self.replaces(v)
                    && let Accumulator::Min(best) | Accumulator::Max(best) = self
                {
                    match best {
                        Some(best) => **best = v.clone(),
                        None => *best = Some(Box::new(v.clone())),
                    }
                }
            }
            Accumulator::Moments(m) => m.add(v)?,
            Accumulator::Items(i) => {
                i.count += 1;
                grow_list(&mut i.items);
                i.items.push(v.clone());
            }
            Accumulator::Distinct(d) => d.of.apply(v)?,
        }
        Ok(())
    }

    /// The aggregate's value.
    ///
    /// # Errors
    ///
    /// 22015 for a duration total out of range; 22003 for an exact total that
    /// no type holds.
    pub(crate) fn finish(&self) -> Result<Value, Error> {
        Ok(match self {
            Accumulator::Rows(n) | Accumulator::Count(n) => Value::Int(*n),
            Accumulator::Min(best) | Accumulator::Max(best) => {
                best.as_deref().cloned().unwrap_or(Value::Null)
            }
            Accumulator::Sum(total) => match total {
                Total::Empty => Value::Null,
                Total::Int(s) => Value::Int(*s),
                Total::Float(f) => Value::Float(*f),
                Total::Over(s) => Value::Float(s.1),
                Total::Exact(e) => e
                    .value()
                    .ok_or_else(|| out_of_range("a SUM that no exact type holds"))?,
                Total::Wide(s) => s.0.clone(),
                Total::Duration(d) => (**d).into(),
                Total::Mean(_) => return Err(super::expr::internal("a sum that holds a mean")),
            },
            Accumulator::Moments(m) => m.finish()?,
            Accumulator::Items(i) => i.finish(),
            Accumulator::Distinct(d) => d.of.finish()?,
        })
    }
}

/// The key of a value of a `DISTINCT` function, in a buffer of its size.
fn encoded(v: &Value) -> Vec<u8> {
    let mut k = Vec::with_capacity(key::size(std::slice::from_ref(v)) as usize);
    key::encode(v, &mut k);
    k
}

//! Index-key encoding (TS-21 Index key encoding, TS-18).
//!
//! [`encode`] writes a value as bytes whose byte-wise order is the approved
//! total order ([`super::total_cmp`]; BR-GQL-002, user decision
//! 2026-10-07): values that the order holds equal, such as 3 and 3.0, get
//! equal bytes, and every encoding is self-delimiting, so the encodings of
//! a composite key concatenate ([`encode_all`]) and compare element by
//! element. Keys are compared only, never decoded: an index entry's value
//! is read from its record.
//!
//! - **Group.** One byte first, in the order of [`Group`]; NULL is 0xF0,
//!   above every other.
//! - **Numbers** (one group for INT64 and FLOAT64): a class byte (−∞,
//!   negative, zero, positive, +∞, NaN), then for a finite non-zero value
//!   its exact binary form: the exponent of its leading one bit (biased,
//!   two bytes) and the bits after it, left-aligned in eight bytes; both
//!   complemented for a negative value. Every `i64` and every finite `f64`
//!   is exact in this form, so equal values have equal bytes, and −0.0 and
//!   +0.0 are both zero.
//!
//!   **Wider numbers** (storage format version 5, rmp #556) extend this form
//!   and leave the keys of `i64` and `f64` as they are:
//!   - *Mantissa.* The eight bytes are a group: the next 63 bits after the
//!     leading one, then a flag in bit 0. An `i64` has at most 63 such bits
//!     and an `f64` 52, so their flag is 0. A flag of 1 says that a bit
//!     further on is set, and another group of the same shape follows; the
//!     flag of the last bit set is 0. There are at most five groups (315
//!     bits), which hold every binary type (at most 255 bits after the
//!     leading one). A decimal without a finite binary form is cut after
//!     its fifth group, whose flag is then 1 with nothing after it: two
//!     different decimals of 39 digits differ within the first 131 bits, so
//!     the cut form still tells them apart, and it sorts above the binary
//!     number with the same 315 bits, which is smaller in magnitude.
//!   - *Exponent.* The two bytes hold `exponent + 1100` when that is
//!     between 1 and 65 534, as every `i64` and `f64` has it. Otherwise
//!     they are 0x0000 (below) or 0xFFFF (above), and the exponent follows
//!     in four bytes, with 2³¹ added.
//!   - A negative value complements every one of these bytes.
//! - **Strings, byte strings, zone names**: the bytes with 0x00 escaped as
//!   0x00 0xFF, ended by 0x00 0x00, so a proper prefix sorts first
//!   (`storekey` and `memcomparable` use similar escapes; studied only).
//! - **Signed integers** in fixed width with the sign bit flipped, big
//!   endian; **floats** of point coordinates in the sortable form of their
//!   bits (sign bit flipped, or all bits for a negative), −0.0 as +0.0 and
//!   NaN highest.
//! - **Lists, paths**: each element after a 0x01 marker, then 0x00, so a
//!   proper prefix sorts first; **records**: the field count, the sorted
//!   names, then the values in name order (Neo4j `MapValue`).

use num_bigint::BigUint;

use super::numeric::{self, Numeric};
use super::{Group, Value, nanos_of_day, sorted_fields, temporal};

/// What the encoder writes to: the bytes ([`Vec`]), or only their number
/// ([`Length`]).
pub(crate) trait Out {
    fn push(&mut self, b: u8);
    fn extend_from_slice(&mut self, b: &[u8]);
}

impl Out for Vec<u8> {
    fn push(&mut self, b: u8) {
        Vec::push(self, b);
    }

    fn extend_from_slice(&mut self, b: &[u8]) {
        Vec::extend_from_slice(self, b);
    }
}

/// The number of bytes an encoding takes, none of which is kept.
struct Length(u64);

impl Out for Length {
    fn push(&mut self, _: u8) {
        self.0 += 1;
    }

    fn extend_from_slice(&mut self, b: &[u8]) {
        self.0 += b.len() as u64;
    }
}

/// The group byte.
fn group_byte(g: Group) -> u8 {
    match g {
        Group::Null => 0xF0,
        g => 0x10 + 4 * g as u8,
    }
}

fn put_i64(out: &mut impl Out, v: i64) {
    out.extend_from_slice(&((v as u64) ^ (1 << 63)).to_be_bytes());
}

fn put_i32(out: &mut impl Out, v: i32) {
    out.extend_from_slice(&((v as u32) ^ (1 << 31)).to_be_bytes());
}

fn put_i128(out: &mut impl Out, v: i128) {
    out.extend_from_slice(&((v as u128) ^ (1 << 127)).to_be_bytes());
}

/// `b` escaped and terminated (module documentation). The catalog's name
/// keys use it too, so that they are prefix-free (TS-17, format version
/// 2).
pub(crate) fn put_bytes(out: &mut impl Out, b: &[u8]) {
    for &x in b {
        out.push(x);
        if x == 0 {
            out.push(0xFF);
        }
    }
    out.extend_from_slice(&[0, 0]);
}

/// The sortable bits of a float coordinate: −0.0 as +0.0, every NaN as
/// one value above +∞.
fn put_f64(out: &mut impl Out, f: f64) {
    let bits = if f.is_nan() {
        u64::MAX
    } else {
        let b = if f == 0.0 { 0 } else { f.to_bits() };
        if b >> 63 == 1 { !b } else { b | 1 << 63 }
    };
    out.extend_from_slice(&bits.to_be_bytes());
}

/// Number classes.
const NEG_INF: u8 = 1;
const NEG: u8 = 2;
const ZERO: u8 = 3;
const POS: u8 = 4;
const POS_INF: u8 = 5;
const NAN: u8 = 6;

/// Exponent bias: the smallest exponent, of the smallest subnormal float,
/// is −1074.
const BIAS: i32 = 1100;

/// The exponent of the leading one bit and the bits after it,
/// left-aligned, of the magnitude `m × 2^e`.
fn normal(m: u64, e: i32) -> (i32, u64) {
    debug_assert!(m != 0);
    let lead = 63 - m.leading_zeros() as i32;
    // Drop the leading one; left-align the rest.
    let rest = if lead == 0 { 0 } else { m << (64 - lead) };
    (e + lead, rest)
}

/// The exact binary form of a number: its class and, for a finite
/// non-zero value, its exponent and mantissa.
fn number_form(v: &Value) -> (u8, i32, u64) {
    match *v {
        Value::Int(0) => (ZERO, 0, 0),
        Value::Int(i) => {
            let (e, m) = normal(i.unsigned_abs(), 0);
            (if i < 0 { NEG } else { POS }, e, m)
        }
        Value::Float(f) => {
            if f.is_nan() {
                (NAN, 0, 0)
            } else if f == f64::INFINITY {
                (POS_INF, 0, 0)
            } else if f == f64::NEG_INFINITY {
                (NEG_INF, 0, 0)
            } else if f == 0.0 {
                (ZERO, 0, 0)
            } else {
                let bits = f.to_bits();
                let exp = ((bits >> 52) & 0x7FF) as i32;
                let frac = bits & ((1 << 52) - 1);
                let (m, e) = if exp == 0 {
                    (frac, -1074)
                } else {
                    (frac | 1 << 52, exp - 1075)
                };
                let (e, m) = normal(m, e);
                (if f < 0.0 { NEG } else { POS }, e, m)
            }
        }
        _ => unreachable!("numbers only"),
    }
}

/// The bits of a mantissa group, and the most groups.
const GROUP: u64 = 63;
const GROUPS: u64 = 5;

/// Appends the class, the exponent and the mantissa groups of `n` (module
/// documentation).
fn put_numeric(n: &Numeric, out: &mut impl Out) {
    // The leading bit and every group.
    let Some(form) = numeric::binary(n, 1 + GROUP * GROUPS) else {
        out.push(ZERO);
        return;
    };
    let (class, mask) = if form.negative { (NEG, 0xFF) } else { (POS, 0) };
    out.push(class);
    let mut put = |bytes: &[u8]| {
        for b in bytes {
            out.push(b ^ mask);
        }
    };
    match u16::try_from(form.top + i64::from(BIAS)) {
        Ok(e) if e != 0 && e != u16::MAX => put(&e.to_be_bytes()),
        _ => {
            put(&if form.top < 0 { [0; 2] } else { [0xFF; 2] });
            // A FLOAT256 has exponents of 19 bits.
            put(&((form.top + (1 << 31)) as u32).to_be_bytes());
        }
    }
    let mut left = form.bits.bits() - 1;
    for _ in 0..GROUPS {
        let take = left.min(GROUP);
        left -= take;
        let part = (&form.bits >> left) & BigUint::from((1u64 << take) - 1);
        let part = part.iter_u64_digits().next().unwrap_or(0) << (GROUP - take);
        let more = form.more || form.bits.trailing_zeros().is_some_and(|z| z < left);
        put(&(part << 1 | u64::from(more)).to_be_bytes());
        if !more {
            break;
        }
    }
}

/// Appends the key encoding of `v` to `out`.
pub(crate) fn encode(v: &Value, out: &mut impl Out) {
    out.push(group_byte(v.group()));
    match v {
        Value::Null => {}
        Value::Bool(b) => out.push(u8::from(*b)),
        Value::Int(_) | Value::Float(_) => {
            let (class, e, m) = number_form(v);
            out.push(class);
            if class == POS || class == NEG {
                let e = u16::try_from(e + BIAS).expect("exponent within the bias");
                let (e, m) = if class == NEG { (!e, !m) } else { (e, m) };
                out.extend_from_slice(&e.to_be_bytes());
                out.extend_from_slice(&m.to_be_bytes());
            }
        }
        Value::Numeric(n) => put_numeric(n, out),
        Value::Node(id) | Value::Edge(id) => out.extend_from_slice(&id.to_be_bytes()),
        Value::Date(d) => {
            out.extend_from_slice(&((d.year() as u16) ^ 0x8000).to_be_bytes());
            out.push(d.month() as u8);
            out.push(d.day() as u8);
        }
        Value::LocalTime(t) => put_i64(out, nanos_of_day(*t)),
        Value::LocalDateTime(dt) => {
            let d = dt.date();
            out.extend_from_slice(&((d.year() as u16) ^ 0x8000).to_be_bytes());
            out.push(d.month() as u8);
            out.push(d.day() as u8);
            put_i64(out, nanos_of_day(dt.time()));
        }
        Value::ZonedTime(z) => {
            put_i64(out, z.nanos_of_day_utc());
            put_i32(out, z.offset);
        }
        Value::ZonedDateTime(z) => {
            let ts = z.zoned.timestamp();
            put_i64(out, ts.as_second());
            put_i32(out, ts.subsec_nanosecond());
            put_i32(out, z.zoned.offset().seconds());
            match z.zone_name() {
                None => out.push(0),
                Some(name) => {
                    out.push(1);
                    put_bytes(out, temporal::normalize_zone(name).as_bytes());
                }
            }
        }
        Value::Duration(d) => {
            let (avg, nanos, months, days, seconds) = d.order_parts();
            put_i128(out, avg);
            out.extend_from_slice(&nanos.to_be_bytes());
            put_i64(out, months);
            put_i64(out, days);
            put_i64(out, seconds);
        }
        Value::String(s) => put_bytes(out, s.as_bytes()),
        Value::Bytes(b) => put_bytes(out, b),
        Value::List(items) => {
            for item in items.iter() {
                out.push(1);
                encode(item, out);
            }
            out.push(0);
        }
        Value::Record(fields) => {
            let sorted = sorted_fields(fields);
            out.extend_from_slice(&(sorted.len() as u32).to_be_bytes());
            for (name, _) in &sorted {
                put_bytes(out, name.as_bytes());
            }
            for (_, value) in &sorted {
                encode(value, out);
            }
        }
        Value::Path(ids) => {
            out.extend_from_slice(&ids.first().copied().unwrap_or(0).to_be_bytes());
            for edge in ids.iter().skip(1).step_by(2) {
                out.push(1);
                out.extend_from_slice(&edge.to_be_bytes());
            }
            out.push(0);
        }
        Value::Point(p) => {
            out.extend_from_slice(&p.srid().code().to_be_bytes());
            out.push(p.srid().dims() as u8);
            for &c in p.coords() {
                put_f64(out, c);
            }
        }
        Value::Graph(id) => out.extend_from_slice(&id.to_be_bytes()),
        Value::Table(t) => {
            let (len, digest, names) = t.identity();
            out.extend_from_slice(&len.to_be_bytes());
            for d in digest {
                out.extend_from_slice(&d.to_be_bytes());
            }
            out.extend_from_slice(&(names.len() as u32).to_be_bytes());
            for n in names {
                put_bytes(out, n);
            }
        }
    }
}

/// The bytes that [`encode`] writes for `values` together, counted by the
/// encoder without writing them: what a buffer for them is charged (rmp
/// #433).
pub(crate) fn size(values: &[Value]) -> u64 {
    let mut n = Length(0);
    for v in values {
        encode(v, &mut n);
    }
    n.0
}

/// The key encoding of the composite key `values` (TS-18): the
/// encodings of its values in order.
pub(crate) fn encode_all(values: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in values {
        encode(v, &mut out);
    }
    out
}

/// Appends the sort key of `v` for `ORDER BY` (TS-20 Sort): its key
/// encoding, with every byte complemented for a descending key. The
/// encodings are self-delimiting, hence prefix-free: two distinct
/// encodings first differ at a position inside both, and complementing
/// reverses that byte comparison, so the bytes of a descending key order
/// as `crate::query::expr::sort_cmp` with `descending` set.
pub(crate) fn encode_order(v: &Value, descending: bool, out: &mut Vec<u8>) {
    let start = out.len();
    encode(v, out);
    if descending {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

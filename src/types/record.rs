//! Record encoding (TS-21 Record encoding): the labels and properties of a
//! node or edge record, the value of its entry in the node or edge tree
//! (TS-06). A record longer than the inline threshold is stored in an
//! overflow chain by the tree (TS-05).
//!
//! **Layout.** The label count (varint), then the label tokens in
//! ascending order, the first as a varint and each later one as the varint
//! delta from the one before; then the properties in ascending key-token
//! order, to the end of the record. Each property is a header byte, the
//! key token as a varint delta from the previous key (the first key
//! itself), then its value's payload.
//!
//! **Header.** Type tag in the high five bits, length class in the low
//! three, Memgraph's one-byte metadata of type and sizes (R-MG @ `847e224`
//! `src/storage/v2/property_store.cpp:63-118`). The length class is the
//! byte width of an integer or a reference (0: zero, 1: 1, 2: 2, 3: 4,
//! 4: 8 bytes), of a float (3: lossless as 4 bytes, 4: 8 bytes), or of the
//! length or count field that precedes a string, byte string, list,
//! record or path (0: empty, 1: 1, 2: 2, 3: 4 bytes). Other types encode
//! their fields as varints and use class 0, except a zoned date-time (0:
//! with an offset; 1: with a named zone, whose name precedes the offset)
//! and a boolean (its value). A zoned date-time's instant is its floor
//! Unix seconds, then nanoseconds in `0..1e9`.
//! Integers are little-endian of minimum width; signed varint fields are
//! zigzag-encoded.
//!
//! **Sizes** (IL001, IL002, IL013, IL015; user decision 2026-10-07):
//! counts and lengths are `u32` fields, so each is at most 2³² − 1; the
//! memory cap bounds them first in practice.
//!
//! **Wide numbers** ([`UINT64`] states their layout): the tag is the
//! narrowest type that holds the value, the unsigned one for a positive
//! integer. A number that INT64 or FLOAT64 holds is read as one of these,
//! whatever its tag.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;

use num_bigint::{BigInt, BigUint, Sign};

use super::decimal::Decimal;
use super::numeric::{self, Num, Numeric};
use super::wide_float::{Format, WideFloat};
use super::{IsoDuration, Point, Srid, Value, ZonedDateTime, ZonedTime, nanos_of_day};
use crate::storage::btree::node;
use crate::sync::Arc;

const NULL: u8 = 0;
const BOOL: u8 = 1;
const INT: u8 = 2;
const FLOAT: u8 = 3;
const STRING: u8 = 4;
const BYTES: u8 = 5;
const LIST: u8 = 6;
const RECORD: u8 = 7;
const PATH: u8 = 8;
const NODE: u8 = 9;
const EDGE: u8 = 10;
const DATE: u8 = 11;
const LOCAL_TIME: u8 = 12;
const LOCAL_DATE_TIME: u8 = 13;
const ZONED_TIME: u8 = 14;
const ZONED_DATE_TIME: u8 = 15;
/// A duration of months alone, as format version 2 wrote it: read, never
/// written (rmp #451).
const MONTHS: u8 = 16;
/// A duration: class 1 is every component, the form written; class 0 is
/// seconds and nanoseconds alone, as format version 2 wrote it.
const DURATION: u8 = 17;
const POINT: u8 = 18;

/// Tags of the numeric types beside INT64 and FLOAT64, part of storage
/// format version 5 (rmp #556). Their payloads, after the header byte and
/// the key delta (module documentation):
///
/// | Tag | Type | Payload |
/// |---|---|---|
/// | 19 | UINT64 (GV11) | unsigned integer |
/// | 20 | UINT128 (GV13) | unsigned integer |
/// | 21 | INT128 (GV14) | two's complement integer |
/// | 22 | UINT256 (GV15) | unsigned integer |
/// | 23 | INT256 (GV16) | two's complement integer |
/// | 24 | DECIMAL (GV17) | the unscaled two's complement integer, then the scale, a varint |
/// | 25 | FLOAT16 (GV20) | class 2: the 2 bytes of the IEEE 754 binary16 |
/// | 26 | FLOAT128 (GV25) | class 5: the 16 bytes of the binary128 |
/// | 27 | FLOAT256 (GV26) | class 6: the 32 bytes of the binary256 |
///
/// Every integer and float is little-endian. An integer takes the smallest
/// length class that holds it; the classes of INT64 (0: zero, 1: 1, 2: 2,
/// 3: 4, 4: 8 bytes) go on with 5: 16 and 6: 32 bytes. Class 7 is invalid,
/// and so is a class whose width the type does not have. A decimal of
/// unscaled value `u` and scale `s` is `u × 10^-s`; the scale is kept as
/// given, so 1.0 and 1.00 are two records with equal index keys. The exact
/// types narrower than 64 bits and FLOAT32 are stored as INT64 and FLOAT64
/// are; so is FLOAT16, whose tag no version writes: reading it is a format
/// error.
const UINT64: u8 = 19;
const UINT128: u8 = 20;
const INT128: u8 = 21;
const UINT256: u8 = 22;
const INT256: u8 = 23;
const DECIMAL: u8 = 24;
const FLOAT128: u8 = 26;
const FLOAT256: u8 = 27;

/// The tags that are reserved and not read.
#[cfg(test)]
pub(crate) const RESERVED: [u8; 1] = [25];

/// The two references that only a row holds, never a node or edge record:
/// a graph's identifier (GE01) and the number of a live binding table (GE02,
/// [`super::table`]), in the length classes of a node reference.
const GRAPH: u8 = 28;
const TABLE: u8 = 29;

/// A slot of a row that shares the value of an earlier slot, whose number
/// follows as a varint: only [`encode_shared_row`] writes it, never inside a
/// value or a stored record.
const SAME: u8 = 30;
/// The fewest bytes of a value for which a row looks for an earlier slot.
const SHARED_BYTES: usize = 64;

/// Why a record cannot be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TooLarge {
    /// A count or length exceeds 2³² − 1 (IL001, IL002, IL013, IL015).
    Size,
    /// A zoned time's offset is outside ±93 599 s, or a
    /// `DURATION(DAY TO SECOND)`'s nanoseconds are not in `0..1e9`: the
    /// decoder would reject the record.
    Range,
}

/// What the encoder writes to: the bytes ([`Vec`]), or only their number
/// ([`Length`]).
trait Out {
    /// Whether what is written will be read back.
    const KEPT: bool;
    fn byte(&mut self, b: u8);
    fn bytes(&mut self, b: &[u8]);
    fn varint(&mut self, v: u64);
}

impl Out for Vec<u8> {
    const KEPT: bool = true;

    fn byte(&mut self, b: u8) {
        self.push(b);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.extend_from_slice(b);
    }

    fn varint(&mut self, v: u64) {
        node::put_varint(self, v);
    }
}

/// The number of bytes an encoding takes, none of which is kept.
struct Length(u64);

impl Out for Length {
    const KEPT: bool = false;

    fn byte(&mut self, _: u8) {
        self.0 += 1;
    }

    fn bytes(&mut self, b: &[u8]) {
        self.0 += b.len() as u64;
    }

    fn varint(&mut self, v: u64) {
        self.0 += node::varint_len(v) as u64;
    }
}

fn put_varint(out: &mut impl Out, v: u64) {
    out.varint(v);
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// The width class of an unsigned integer: 0 for zero, else 1..4 for 1, 2,
/// 4 or 8 bytes.
fn width_class(v: u64) -> u8 {
    match v {
        0 => 0,
        1..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFFFF_FFFF => 3,
        _ => 4,
    }
}

fn width(class: u8) -> usize {
    [0, 1, 2, 4, 8, 16, 32][usize::from(class)]
}

/// Appends a wide integer: its header with the smallest class, and its
/// `bytes`, little-endian, extended with `fill`.
fn put_big(out: &mut impl Out, tag: u8, bytes: &[u8], fill: u8) {
    // Zero is one byte in `num-bigint`, and none here.
    let len = if bytes == [0] { 0 } else { bytes.len() };
    let class = (0..6).find(|c| width(*c) >= len).unwrap_or(6);
    out.byte(tag << 3 | class);
    out.bytes(&bytes[..len]);
    for _ in len..width(class) {
        out.byte(fill);
    }
}

/// Appends a number beyond INT64 and FLOAT64 ([`UINT64`]).
fn put_numeric(out: &mut impl Out, n: &Numeric) {
    let signed = |out: &mut _, tag, n: &BigInt| {
        let fill = if n.sign() == Sign::Minus { 0xFF } else { 0 };
        put_big(out, tag, &n.to_signed_bytes_le(), fill);
    };
    match &n.0 {
        Num::Int(n) if n.sign() == Sign::Minus => {
            let tag = if i128::try_from(n).is_ok() {
                INT128
            } else {
                INT256
            };
            signed(out, tag, n);
        }
        Num::Int(n) => {
            let tag = match n.bits() {
                ..=64 => UINT64,
                65..=128 => UINT128,
                _ => UINT256,
            };
            put_big(out, tag, &n.magnitude().to_bytes_le(), 0);
        }
        Num::Decimal(d) => {
            signed(out, DECIMAL, &BigInt::from(d.unscaled()));
            put_varint(out, u64::from(d.scale()));
        }
        Num::Float(w) => {
            let (tag, format, class) = if w.fits(Format::B128) {
                (FLOAT128, Format::B128, 5)
            } else {
                (FLOAT256, Format::B256, 6)
            };
            let mut bytes = w.to_bits(format).to_bytes_le();
            bytes.resize(width(class), 0);
            out.byte(tag << 3 | class);
            out.bytes(&bytes);
        }
    }
}

fn put_uint(out: &mut impl Out, v: u64, class: u8) {
    out.bytes(&v.to_le_bytes()[..width(class)]);
}

/// The class and bytes of a length or count, at most `u32`.
fn put_len(out: &mut impl Out, header: u8, n: usize) -> Result<(), TooLarge> {
    let n = u32::try_from(n).map_err(|_| TooLarge::Size)?;
    let class = width_class(u64::from(n)).min(3);
    out.byte(header << 3 | class);
    put_uint(out, u64::from(n), class);
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Whether this thread writes durations as format version 2 did.
    static FORMAT_2: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with the durations that this thread encodes in the forms of
/// format version 2, for the tests of its migration.
#[cfg(test)]
pub(crate) fn with_format_2<T>(f: impl FnOnce() -> T) -> T {
    FORMAT_2.set(true);
    let r = f();
    FORMAT_2.set(false);
    r
}

/// Appends a value as header byte and payload.
fn put_value<O: Out>(out: &mut O, v: &Value) -> Result<(), TooLarge> {
    let head = |out: &mut O, tag: u8, class: u8| out.byte(tag << 3 | class);
    match v {
        Value::Null => head(out, NULL, 0),
        Value::Bool(b) => head(out, BOOL, u8::from(*b)),
        Value::Int(i) => {
            // The smallest width that holds the value sign-extended.
            let class = if *i == 0 {
                0
            } else if i8::try_from(*i).is_ok() {
                1
            } else if i16::try_from(*i).is_ok() {
                2
            } else if i32::try_from(*i).is_ok() {
                3
            } else {
                4
            };
            head(out, INT, class);
            put_uint(out, *i as u64, class);
        }
        Value::Float(f) => {
            let narrow = *f as f32;
            if f64::from(narrow).to_bits() == f.to_bits() {
                head(out, FLOAT, 3);
                out.bytes(&narrow.to_le_bytes());
            } else {
                head(out, FLOAT, 4);
                out.bytes(&f.to_le_bytes());
            }
        }
        Value::Numeric(n) => put_numeric(out, n),
        Value::String(s) => {
            put_len(out, STRING, s.len())?;
            out.bytes(s.as_bytes());
        }
        Value::Bytes(b) => {
            put_len(out, BYTES, b.len())?;
            out.bytes(b);
        }
        Value::List(items) => {
            put_len(out, LIST, items.len())?;
            for item in items.iter() {
                put_value(out, item)?;
            }
        }
        Value::Record(fields) => {
            put_len(out, RECORD, fields.len())?;
            for (name, value) in fields.iter() {
                u32::try_from(name.len()).map_err(|_| TooLarge::Size)?;
                put_varint(out, name.len() as u64);
                out.bytes(name.as_bytes());
                put_value(out, value)?;
            }
        }
        Value::Path(ids) => {
            put_len(out, PATH, ids.len())?;
            for &id in ids.iter() {
                put_varint(out, id);
            }
        }
        Value::Node(id) | Value::Edge(id) => {
            let class = width_class(*id);
            head(
                out,
                if matches!(v, Value::Node(_)) {
                    NODE
                } else {
                    EDGE
                },
                class,
            );
            put_uint(out, *id, class);
        }
        Value::Date(d) => {
            head(out, DATE, 0);
            put_date(out, *d);
        }
        Value::LocalTime(t) => {
            head(out, LOCAL_TIME, 0);
            put_varint(out, nanos_of_day(*t) as u64);
        }
        Value::LocalDateTime(dt) => {
            head(out, LOCAL_DATE_TIME, 0);
            put_date(out, dt.date());
            put_varint(out, nanos_of_day(dt.time()) as u64);
        }
        Value::ZonedTime(z) => {
            Offset::from_seconds(z.offset).map_err(|_| TooLarge::Range)?;
            head(out, ZONED_TIME, 0);
            put_varint(out, nanos_of_day(z.time) as u64);
            put_varint(out, zigzag(i64::from(z.offset)));
        }
        Value::ZonedDateTime(z) => {
            let name = z.zone_name();
            head(out, ZONED_DATE_TIME, u8::from(name.is_some()));
            // Floor seconds and nanoseconds in `0..1e9`, as Java's
            // `Instant` and Neo4j's property store keep them: jiff gives
            // the fractional second the instant's sign (TS-21).
            let ts = z.zoned.timestamp();
            let (secs, nanos) = match ts.subsec_nanosecond() {
                n if n < 0 => (ts.as_second() - 1, n + 1_000_000_000),
                n => (ts.as_second(), n),
            };
            put_varint(out, zigzag(secs));
            put_varint(out, nanos as u64);
            // A named zone keeps its offset too, so the value decodes the
            // same on a host without the zone or with other rules (TS-21).
            if let Some(n) = name {
                put_varint(out, n.len() as u64);
                out.bytes(n.as_bytes());
            }
            put_varint(out, zigzag(i64::from(z.zoned.offset().seconds())));
        }
        #[cfg(test)]
        Value::Duration(d) if FORMAT_2.get() => {
            assert_eq!(d.days(), 0, "format version 2 has no days");
            if d.months() != 0 {
                assert_eq!((d.seconds(), d.nanos()), (0, 0), "months alone");
                head(out, MONTHS, 0);
                put_varint(out, zigzag(d.months()));
            } else {
                head(out, DURATION, 0);
                put_varint(out, zigzag(d.seconds()));
                put_varint(out, u64::from(d.nanos()));
            }
        }
        Value::Duration(d) => {
            head(out, DURATION, 1);
            for n in [d.months(), d.days(), d.seconds()] {
                put_varint(out, zigzag(n));
            }
            put_varint(out, u64::from(d.nanos()));
        }
        Value::Point(p) => {
            head(out, POINT, 0);
            put_varint(out, u64::from(p.srid().code()));
            for c in p.coords() {
                out.bytes(&c.to_le_bytes());
            }
        }
        Value::Graph(id) => {
            let class = width_class(*id);
            head(out, GRAPH, class);
            put_uint(out, *id, class);
        }
        Value::Table(t) => {
            let n = t.number(O::KEPT);
            let class = width_class(n);
            head(out, TABLE, class);
            put_uint(out, n, class);
        }
    }
    Ok(())
}

fn put_date(out: &mut impl Out, d: Date) {
    put_varint(out, zigzag(i64::from(d.year())));
    out.byte(d.month() as u8);
    out.byte(d.day() as u8);
}

/// Encodes a record with `labels` and properties `props` (key token,
/// value) into `out`. Labels and keys are sorted here; a repeated label is
/// kept once, and a repeated key keeps its last value.
///
/// # Errors
///
/// [`TooLarge::Size`] if a count or length exceeds 2³² − 1;
/// [`TooLarge::Range`] if a value is outside the domain [`decode`] accepts.
pub(crate) fn encode(
    labels: &[u64],
    props: &[(u64, Value)],
    out: &mut Vec<u8>,
) -> Result<(), TooLarge> {
    let mut labels = labels.to_vec();
    labels.sort_unstable();
    labels.dedup();
    u32::try_from(labels.len()).map_err(|_| TooLarge::Size)?;
    put_varint(out, labels.len() as u64);
    let mut prev = 0;
    for (i, &l) in labels.iter().enumerate() {
        put_varint(out, if i == 0 { l } else { l - prev });
        prev = l;
    }
    let mut keys: Vec<usize> = (0..props.len()).collect();
    // Stable: equal keys keep their order, and the last one wins below.
    keys.sort_by_key(|&i| props[i].0);
    let mut last: Option<u64> = None;
    let mut entries: Vec<&(u64, Value)> = Vec::with_capacity(props.len());
    for i in keys {
        if last == Some(props[i].0) {
            entries.pop();
        }
        last = Some(props[i].0);
        entries.push(&props[i]);
    }
    u32::try_from(entries.len()).map_err(|_| TooLarge::Size)?;
    let mut prev: Option<u64> = None;
    for (k, v) in entries {
        let start = out.len();
        put_value(out, v)?;
        // The key delta goes right after the header byte.
        let delta = prev.map_or(*k, |p| k - p);
        let mut d = Vec::with_capacity(4);
        put_varint(&mut d, delta);
        out.splice(start + 1..start + 1, d);
        prev = Some(*k);
    }
    Ok(())
}

/// The bytes `v` takes in the record encoding: its header and payload
/// (TS-21), the measure of the byte limit (FR-LIM-002). A value the
/// encoding cannot hold is measured by what it writes before failing.
///
/// The encoder counts them without writing them: a value of shared parts may
/// take far more bytes encoded than in memory (rmp #411).
pub(crate) fn value_size(v: &Value) -> u64 {
    let mut n = Length(0);
    let _ = put_value(&mut n, v);
    n.0
}

/// The memory that decoding a value takes on the heap (TS-20 Rows in
/// flight).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Built {
    /// The bytes of the value, besides its own slot.
    pub(crate) bytes: u64,
    /// The bytes of its lists, records and paths. Each is read into a
    /// vector, which holds up to twice them, and then copied.
    pub(crate) copied: u64,
}

impl Built {
    /// Adds a shared slice of `n` elements of `size` bytes.
    fn slice(&mut self, size: usize, n: usize) {
        let bytes = size as u64 * n as u64;
        self.bytes += 16 + bytes;
        self.copied += bytes;
    }
}

/// A cursor over encoded bytes; every read is checked.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
    /// The deepest nesting of lists and records accepted.
    max_depth: u32,
}

impl Reader<'_> {
    /// Whether the bytes are of a row, which alone may hold [`GRAPH`] and
    /// [`TABLE`]: in a node or edge record they are malformed.
    fn rows(&self) -> bool {
        self.max_depth == ROW_DEPTH
    }

    fn byte(&mut self) -> Option<u8> {
        let v = *self.b.get(self.at)?;
        self.at += 1;
        Some(v)
    }

    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    /// PERF (rmp #670): one byte, the usual length of a count, a key delta
    /// and a small number, inline.
    #[inline]
    fn varint(&mut self) -> Option<u64> {
        match self.b.get(self.at) {
            Some(&b) if b < 0x80 => {
                self.at += 1;
                Some(u64::from(b))
            }
            _ => self.long_varint(),
        }
    }

    /// [`Reader::varint`] of any length.
    fn long_varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            // The tenth byte holds the highest bit alone: any other bit
            // would be lost (rmp #460).
            if shift == 63 && b > 1 {
                return None;
            }
            v |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    fn uint(&mut self, class: u8) -> Option<u64> {
        if class > 4 {
            return None;
        }
        let s = self.take(width(class))?;
        // PERF (rmp #670): a load per width, not a copy of a length the
        // compiler does not know, which calls `memcpy`.
        Some(match *s {
            [] => 0,
            [a] => u64::from(a),
            [a, b] => u64::from(u16::from_le_bytes([a, b])),
            [a, b, c, d] => u64::from(u32::from_le_bytes([a, b, c, d])),
            _ => u64::from_le_bytes(s.try_into().ok()?),
        })
    }

    /// A wide integer of at most `most`'s width.
    fn big(&mut self, class: u8, most: u8, signed: bool) -> Option<BigInt> {
        if class > most {
            return None;
        }
        let bytes = self.take(width(class))?;
        Some(if signed {
            BigInt::from_signed_bytes_le(bytes)
        } else {
            BigInt::from_bytes_le(Sign::Plus, bytes)
        })
    }

    fn len(&mut self, class: u8) -> Option<usize> {
        if class > 3 {
            return None;
        }
        usize::try_from(self.uint(class)?).ok()
    }

    fn date(&mut self) -> Option<Date> {
        let y = i16::try_from(unzigzag(self.varint()?)).ok()?;
        let m = self.byte()? as i8;
        let d = self.byte()? as i8;
        Date::new(y, m, d).ok()
    }

    fn time(&mut self) -> Option<Time> {
        let n = self.varint()?;
        if n >= 86_400 * 1_000_000_000 {
            return None;
        }
        let secs = n / 1_000_000_000;
        Time::new(
            (secs / 3600) as i8,
            (secs % 3600 / 60) as i8,
            (secs % 60) as i8,
            (n % 1_000_000_000) as i32,
        )
        .ok()
    }

    fn value(&mut self, depth: u32) -> Option<Value> {
        let h = self.byte()?;
        self.payload(h, depth)
    }

    /// The value whose header byte `h` was just read.
    fn payload(&mut self, h: u8, depth: u32) -> Option<Value> {
        // Nested lists and records are bounded: a format error, not a stack
        // overflow, ends a malformed one.
        if depth > self.max_depth {
            return None;
        }
        let (tag, class) = (h >> 3, h & 7);
        Some(match tag {
            NULL if class == 0 => Value::Null,
            BOOL if class <= 1 => Value::Bool(class == 1),
            INT => {
                let raw = self.uint(class)?;
                let w = width(class) as u32 * 8;
                // Sign-extend from the stored width.
                Value::Int(if w == 0 {
                    0
                } else {
                    ((raw << (64 - w)) as i64) >> (64 - w)
                })
            }
            FLOAT if class == 3 => Value::Float(f64::from(f32::from_le_bytes(
                self.take(4)?.try_into().ok()?,
            ))),
            FLOAT if class == 4 => Value::Float(f64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            UINT64 => numeric::int(self.big(class, 4, false)?)?,
            UINT128 => numeric::int(self.big(class, 5, false)?)?,
            INT128 => numeric::int(self.big(class, 5, true)?)?,
            UINT256 => numeric::int(self.big(class, 6, false)?)?,
            INT256 => numeric::int(self.big(class, 6, true)?)?,
            DECIMAL => {
                let unscaled = self.big(class, 5, true)?;
                let scale = u16::try_from(self.varint()?).ok()?;
                Decimal::from_big(&unscaled, scale)?.into()
            }
            FLOAT128 | FLOAT256 => {
                let (format, whole) = if tag == FLOAT128 {
                    (Format::B128, 5)
                } else {
                    (Format::B256, 6)
                };
                if class != whole {
                    return None;
                }
                let bits = BigUint::from_bytes_le(self.take(width(class))?);
                numeric::wide(WideFloat::from_bits(bits, format)?)
            }
            STRING => {
                let n = self.len(class)?;
                Value::String(Arc::from(std::str::from_utf8(self.take(n)?).ok()?))
            }
            BYTES => {
                let n = self.len(class)?;
                Value::Bytes(Arc::from(self.take(n)?))
            }
            LIST => {
                let n = self.len(class)?;
                let mut items = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    items.push(self.value(depth + 1)?);
                }
                Value::List(items.into())
            }
            RECORD => {
                let n = self.len(class)?;
                let mut fields = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    let len = usize::try_from(self.varint()?).ok()?;
                    let name = std::str::from_utf8(self.take(len)?).ok()?;
                    fields.push((Arc::from(name), self.value(depth + 1)?));
                }
                Value::Record(fields.into())
            }
            PATH => {
                let n = self.len(class)?;
                let mut ids = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    ids.push(self.varint()?);
                }
                Value::Path(ids.into())
            }
            NODE => Value::Node(self.uint(class)?),
            EDGE => Value::Edge(self.uint(class)?),
            GRAPH if self.rows() => Value::Graph(self.uint(class)?),
            TABLE if self.rows() => {
                Value::Table(super::table::Table::by_number(self.uint(class)?)?)
            }
            DATE if class == 0 => Value::Date(self.date()?),
            LOCAL_TIME if class == 0 => Value::LocalTime(self.time()?),
            LOCAL_DATE_TIME if class == 0 => {
                let d = self.date()?;
                Value::LocalDateTime(DateTime::from_parts(d, self.time()?))
            }
            ZONED_TIME if class == 0 => {
                let time = self.time()?;
                let offset = i32::try_from(unzigzag(self.varint()?)).ok()?;
                Offset::from_seconds(offset).ok()?;
                Value::ZonedTime(ZonedTime { time, offset })
            }
            ZONED_DATE_TIME if class <= 1 => {
                let secs = unzigzag(self.varint()?);
                let nanos = i32::try_from(self.varint()?).ok()?;
                if !(0..1_000_000_000).contains(&nanos) {
                    return None;
                }
                let ts = Timestamp::new(secs, nanos).ok()?;
                let name = if class == 1 {
                    let len = usize::try_from(self.varint()?).ok()?;
                    Some(std::str::from_utf8(self.take(len)?).ok()?.to_owned())
                } else {
                    None
                };
                let off = i32::try_from(unzigzag(self.varint()?)).ok()?;
                let off = Offset::from_seconds(off).ok()?;
                let z = match name {
                    Some(name) => ZonedDateTime::stored(ts, &name, off),
                    None => ZonedDateTime::with_offset(ts, off),
                };
                Value::ZonedDateTime(Box::new(z))
            }
            MONTHS if class == 0 => IsoDuration::stored(unzigzag(self.varint()?), 0, 0, 0)?.into(),
            DURATION if class <= 1 => {
                let (mut months, mut days) = (0, 0);
                if class == 1 {
                    months = unzigzag(self.varint()?);
                    days = unzigzag(self.varint()?);
                }
                let seconds = unzigzag(self.varint()?);
                let nanos = u32::try_from(self.varint()?).ok()?;
                IsoDuration::stored(months, days, seconds, nanos)?.into()
            }
            POINT if class == 0 => {
                let srid = Srid::from_code(u32::try_from(self.varint()?).ok()?)?;
                let mut c = Vec::with_capacity(3);
                for _ in 0..srid.dims() {
                    c.push(f64::from_le_bytes(self.take(8)?.try_into().ok()?));
                }
                Value::Point(Box::new(Point::stored(srid, &c)?))
            }
            _ => return None,
        })
    }
}

impl Reader<'_> {
    /// Skips the value whose header byte `h` was just read. With `check`,
    /// it accepts exactly the bytes [`Reader::payload`] accepts, without
    /// building the value; without it, the bytes must already have been
    /// accepted that way, and a string's UTF-8 is not checked again.
    ///
    /// PERF (rmp #243): a label test and an index build read a few fields
    /// of a record; building every value (an `Arc` per string) was 25.2 %
    /// of the Portal BASE pass at cap 25 % and 49 % of an index build. The
    /// skip keeps every check of the full decode (DECISION on rmp #243),
    /// so a malformed record is still reported wherever it was. Temporal
    /// values get the checks of their decode without being built; points
    /// and invalid tag and class pairs are decoded and dropped, the same
    /// checks by construction.
    fn skip(&mut self, h: u8, depth: u32, check: bool) -> Option<()> {
        if depth > self.max_depth {
            return None;
        }
        let (tag, class) = (h >> 3, h & 7);
        match tag {
            NULL if class == 0 => {}
            BOOL if class <= 1 => {}
            INT | NODE | EDGE => {
                self.uint(class)?;
            }
            // Without `check`, a table was found when the row was accepted.
            GRAPH | TABLE if self.rows() && !check => {
                self.uint(class)?;
            }
            FLOAT if class == 3 => {
                self.take(4)?;
            }
            FLOAT if class == 4 => {
                self.take(8)?;
            }
            STRING => {
                let n = self.len(class)?;
                let s = self.take(n)?;
                if check {
                    std::str::from_utf8(s).ok()?;
                }
            }
            BYTES => {
                let n = self.len(class)?;
                self.take(n)?;
            }
            LIST => {
                let n = self.len(class)?;
                for _ in 0..n {
                    let h = self.byte()?;
                    self.skip(h, depth + 1, check)?;
                }
            }
            RECORD => {
                let n = self.len(class)?;
                for _ in 0..n {
                    let len = usize::try_from(self.varint()?).ok()?;
                    let name = self.take(len)?;
                    if check {
                        std::str::from_utf8(name).ok()?;
                    }
                    let h = self.byte()?;
                    self.skip(h, depth + 1, check)?;
                }
            }
            PATH => {
                let n = self.len(class)?;
                for _ in 0..n {
                    self.varint()?;
                }
            }
            // The temporal checks of `payload`, without building the value:
            // a zoned date-time's zone lookup and allocation (in an SNB
            // `creationDate`) cost more than the rest of a property read.
            DATE if class == 0 => {
                self.date()?;
            }
            LOCAL_TIME if class == 0 => {
                self.time()?;
            }
            LOCAL_DATE_TIME if class == 0 => {
                self.date()?;
                self.time()?;
            }
            ZONED_TIME if class == 0 => {
                self.time()?;
                Offset::from_seconds(i32::try_from(unzigzag(self.varint()?)).ok()?).ok()?;
            }
            ZONED_DATE_TIME if class <= 1 => {
                let secs = unzigzag(self.varint()?);
                let nanos = i32::try_from(self.varint()?).ok()?;
                if !(0..1_000_000_000).contains(&nanos) {
                    return None;
                }
                Timestamp::new(secs, nanos).ok()?;
                if class == 1 {
                    let len = usize::try_from(self.varint()?).ok()?;
                    let name = self.take(len)?;
                    if check {
                        std::str::from_utf8(name).ok()?;
                    }
                }
                // `ZonedDateTime::stored` and `with_offset` cannot fail.
                Offset::from_seconds(i32::try_from(unzigzag(self.varint()?)).ok()?).ok()?;
            }
            MONTHS if class == 0 => {
                self.varint()?;
            }
            DURATION if class <= 1 => {
                // The months and days of class 1, then the seconds.
                for _ in 0..=2 * class {
                    self.varint()?;
                }
                if u32::try_from(self.varint()?).ok()? >= 1_000_000_000 {
                    return None;
                }
            }
            _ => {
                self.payload(h, depth)?;
            }
        }
        Some(())
    }

    /// Skips the value whose header byte `h` was just read and returns the
    /// items it holds ([`count_items`]).
    fn count(&mut self, h: u8, depth: u32) -> Option<u64> {
        if depth > self.max_depth {
            return None;
        }
        let (tag, class) = (h >> 3, h & 7);
        if !matches!(tag, LIST | RECORD | PATH) {
            self.skip(h, depth, false)?;
            return Some(0);
        }
        let n = self.len(class)?;
        // Each item takes a byte at least, so the sum cannot overflow.
        let mut items = 0;
        for _ in 0..n {
            items += 1;
            if tag == PATH {
                self.varint()?;
                continue;
            }
            if tag == RECORD {
                let len = usize::try_from(self.varint()?).ok()?;
                self.take(len)?;
            }
            let h = self.byte()?;
            items += self.count(h, depth + 1)?;
        }
        Some(items)
    }

    /// The earlier slot that slot `i` of a row shares, when [`SAME`] is next;
    /// `None` for a slot that is not before it.
    fn same(&mut self, i: usize) -> Option<Option<usize>> {
        if self.b.get(self.at) != Some(&(SAME << 3)) {
            return Some(None);
        }
        self.at += 1;
        let j = usize::try_from(self.varint()?).ok()?;
        (j < i).then_some(Some(j))
    }

    /// Skips the value whose header byte `h` was just read and adds to `s`
    /// what [`Reader::payload`] would build for it.
    fn built(&mut self, h: u8, depth: u32, s: &mut Built) -> Option<()> {
        if depth > self.max_depth {
            return None;
        }
        let (tag, class) = (h >> 3, h & 7);
        match tag {
            STRING | BYTES => {
                let n = self.len(class)?;
                self.take(n)?;
                s.bytes += 16 + n as u64;
            }
            LIST => {
                let n = self.len(class)?;
                s.slice(size_of::<Value>(), n);
                for _ in 0..n {
                    let h = self.byte()?;
                    self.built(h, depth + 1, s)?;
                }
            }
            RECORD => {
                let n = self.len(class)?;
                s.slice(size_of::<(Arc<str>, Value)>(), n);
                for _ in 0..n {
                    let len = usize::try_from(self.varint()?).ok()?;
                    self.take(len)?;
                    s.bytes += 16 + len as u64;
                    let h = self.byte()?;
                    self.built(h, depth + 1, s)?;
                }
            }
            PATH => {
                let n = self.len(class)?;
                s.slice(size_of::<u64>(), n);
                for _ in 0..n {
                    self.varint()?;
                }
            }
            _ => {
                self.skip(h, depth, false)?;
                // As `query::exec::value_bytes` counts them.
                s.bytes += match tag {
                    MONTHS | DURATION | POINT => 32,
                    ZONED_DATE_TIME => 96,
                    UINT64..=FLOAT256 => numeric::BYTES as u64,
                    _ => 0,
                };
            }
        }
        Some(())
    }

    /// Reads the next property's header byte and key, `prev` being the
    /// previous key: the key delta rules of [`decode`].
    fn prop_head(&mut self, prev: Option<u64>) -> Option<(u8, u64)> {
        let h = self.byte()?;
        let d = self.varint()?;
        let k = match prev {
            None => d,
            Some(p) if d > 0 => p.checked_add(d)?,
            Some(_) => return None,
        };
        Some((h, k))
    }
}

/// The label tokens at the start of a record (module documentation).
fn read_labels(r: &mut Reader<'_>) -> Option<Vec<u64>> {
    let n = usize::try_from(r.varint()?).ok()?;
    let mut labels = Vec::with_capacity(n.min(1024));
    for i in 0..n {
        let d = r.varint()?;
        let l = if i == 0 {
            d
        } else {
            if d == 0 {
                return None;
            }
            labels.last().copied().unwrap_or(0u64).checked_add(d)?
        };
        labels.push(l);
    }
    Some(labels)
}

/// The label tokens of a record, in ascending order, without decoding its
/// properties (the statistics, TS-17). `None` for malformed label bytes.
pub(crate) fn decode_labels(b: &[u8]) -> Option<Vec<u64>> {
    read_labels(&mut Reader {
        b,
        at: 0,
        max_depth: RECORD_DEPTH,
    })
}

/// A decoded record: its label tokens, and its properties as (key token,
/// value) in key order.
pub(crate) type Decoded = (Vec<u64>, Vec<(u64, Value)>);

/// Decodes a record: its labels and its properties in key order. `None`
/// for malformed bytes, a reserved tag included, or a named zone the
/// operating system does not know.
pub(crate) fn decode(b: &[u8]) -> Option<Decoded> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: RECORD_DEPTH,
    };
    let labels = read_labels(&mut r)?;
    let mut props = Vec::new();
    let mut prev: Option<u64> = None;
    while r.at < b.len() {
        // The header byte, then the key delta, then the payload.
        let (h, k) = r.prop_head(prev)?;
        props.push((k, r.payload(h, 0)?));
        prev = Some(k);
    }
    Some((labels, props))
}

/// Decodes a record as [`decode`] does, but builds only the properties
/// whose key is in the slice `keys` returns for the record's labels; every
/// other property is checked without being built ([`Reader::skip`]).
/// `None` exactly when [`decode`] returns `None`; otherwise the labels are
/// [`decode`]'s and the properties are [`decode`]'s with a key in that
/// slice, in key order.
pub(crate) fn decode_selected<'k>(
    b: &[u8],
    keys: impl FnOnce(&[u64]) -> &'k [u64],
) -> Option<Decoded> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: RECORD_DEPTH,
    };
    let labels = read_labels(&mut r)?;
    let keys = keys(&labels);
    let mut props = Vec::new();
    let mut prev: Option<u64> = None;
    while r.at < b.len() {
        let (h, k) = r.prop_head(prev)?;
        if keys.contains(&k) {
            props.push((k, r.payload(h, 0)?));
        } else {
            r.skip(h, 0, true)?;
        }
        prev = Some(k);
    }
    Some((labels, props))
}

/// The items a decoded record `b` holds: its list items, record fields and
/// path elements, nested ones included, counted without building a value.
/// `token` is called with each label token and property key. `None` only
/// for bytes that [`decode`] refuses too: a caller that must know the
/// memory of a record before it decodes it asks here (TS-26 Record
/// memory).
pub(crate) fn count_items(b: &[u8], mut token: impl FnMut(u64)) -> Option<u64> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: RECORD_DEPTH,
    };
    let mut label = 0u64;
    for _ in 0..r.varint()? {
        label = label.checked_add(r.varint()?)?;
        token(label);
    }
    let mut items = 0;
    let mut prev: Option<u64> = None;
    while r.at < b.len() {
        let (h, k) = r.prop_head(prev)?;
        token(k);
        items += r.count(h, 0)?;
        prev = Some(k);
    }
    Some(items)
}

/// Checks a record as [`decode`] does and returns the offset of its
/// properties, without building a label or a property: `None` exactly when
/// [`decode`] returns `None`. [`decode_labels`] then reads the labels, and
/// [`property`] one property from the bytes at that offset.
pub(crate) fn check(b: &[u8]) -> Option<usize> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: RECORD_DEPTH,
    };
    // The checks of `read_labels`.
    let mut label = 0u64;
    for i in 0..r.varint()? {
        let d = r.varint()?;
        if i > 0 && d == 0 {
            return None;
        }
        label = label.checked_add(d)?;
    }
    let at = r.at;
    let mut prev: Option<u64> = None;
    while r.at < b.len() {
        let (h, k) = r.prop_head(prev)?;
        r.skip(h, 0, true)?;
        prev = Some(k);
    }
    Some(at)
}

/// The value of property `key` in `props`, the property bytes of a record
/// that [`check`] accepted (from its offset to the end): the value
/// [`decode`] gives that key, or [`Value::Null`] if the record has none.
/// `None` only for bytes [`check`] did not accept. Keys ascend, so
/// the walk stops at the first key above `key`.
pub(crate) fn property(props: &[u8], key: u64) -> Option<Value> {
    let mut r = Reader {
        b: props,
        at: 0,
        max_depth: RECORD_DEPTH,
    };
    let mut prev: Option<u64> = None;
    while r.at < props.len() {
        let (h, k) = r.prop_head(prev)?;
        if k == key {
            return r.payload(h, 0);
        }
        if k > key {
            return Some(Value::Null);
        }
        r.skip(h, 0, false)?;
        prev = Some(k);
    }
    Some(Value::Null)
}

/// The deepest nesting of lists and records a stored record may hold.
const RECORD_DEPTH: u32 = 64;

/// The deepest nesting of lists and records the row codec decodes: deeper
/// than the parser's nesting limit (256, `crate::query::parser::MAX_DEPTH`).
pub(crate) const ROW_DEPTH: u32 = 1024;

/// Appends `v` in the value payload of the record encoding (TS-21 Row
/// codec): its header byte, then its payload. The encoding is lossless:
/// integers exact, floats bit-exact, record fields in their order.
///
/// # Errors
///
/// As [`encode`].
pub(crate) fn encode_value(v: &Value, out: &mut Vec<u8>) -> Result<(), TooLarge> {
    put_value(out, v)
}

/// Decodes the value [`encode_value`] wrote at the start of `b`, and
/// returns it with the bytes it took. `None` for malformed bytes or a
/// nesting deeper than [`ROW_DEPTH`].
pub(crate) fn decode_value(b: &[u8]) -> Option<(Value, usize)> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: ROW_DEPTH,
    };
    let v = r.value(0)?;
    Some((v, r.at))
}

/// What [`decode_value`] builds from the start of `b`, and the bytes it
/// takes, without building it. `None` only for bytes [`decode_value`]
/// refuses.
pub(crate) fn value_built(b: &[u8]) -> Option<(Built, usize)> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: ROW_DEPTH,
    };
    let mut s = Built::default();
    let h = r.byte()?;
    r.built(h, 0, &mut s)?;
    Some((s, r.at))
}

/// Appends the row `row` (TS-21 Row codec): its slot count as a varint,
/// then each slot as [`encode_value`] writes it.
///
/// # Errors
///
/// As [`encode`].
pub(crate) fn encode_row(row: &[Value], out: &mut Vec<u8>) -> Result<(), TooLarge> {
    u32::try_from(row.len()).map_err(|_| TooLarge::Size)?;
    put_varint(out, row.len() as u64);
    for v in row {
        put_value(out, v)?;
    }
    Ok(())
}

/// The first slot of `row` before slot `i` whose value slot `i` shares:
/// the same memory, of [`SHARED_BYTES`] or more.
fn shared_slot(row: &[Value], i: usize) -> Option<usize> {
    fn at<T>(v: &Arc<[T]>) -> Option<*const u8> {
        (size_of_val::<[T]>(v) >= SHARED_BYTES).then(|| Arc::as_ptr(v).cast())
    }
    let of = |v: &Value| match v {
        Value::String(s) => (s.len() >= SHARED_BYTES).then(|| Arc::as_ptr(s).cast::<u8>()),
        Value::Bytes(b) => at(b),
        Value::List(l) => at(l),
        Value::Record(r) => at(r),
        Value::Path(p) => at(p),
        _ => None,
    };
    let p = of(&row[i])?;
    row[..i].iter().position(|v| of(v) == Some(p))
}

/// As [`encode_row`], but a large value that several slots share is written
/// once, and [`decode_row`] shares it again. Equal rows may give different
/// bytes, so this is only for rows that are read back.
///
/// # Errors
///
/// As [`encode`].
pub(crate) fn encode_shared_row(row: &[Value], out: &mut Vec<u8>) -> Result<(), TooLarge> {
    u32::try_from(row.len()).map_err(|_| TooLarge::Size)?;
    put_varint(out, row.len() as u64);
    for (i, v) in row.iter().enumerate() {
        match shared_slot(row, i) {
            Some(j) => {
                out.push(SAME << 3);
                put_varint(out, j as u64);
            }
            None => put_value(out, v)?,
        }
    }
    Ok(())
}

/// The bytes [`encode_shared_row`] writes for `row`.
pub(crate) fn shared_row_size(row: &[Value]) -> u64 {
    let slot = |(i, v)| match shared_slot(row, i) {
        Some(j) => 1 + node::varint_len(j as u64) as u64,
        None => value_size(v),
    };
    node::varint_len(row.len() as u64) as u64 + row.iter().enumerate().map(slot).sum::<u64>()
}

/// The slots a decoded row has room for before any is read: a damaged count
/// allocates no more.
const ROW_SLOTS: usize = 1024;

/// What [`decode_row`] builds from `b`, without building it. The slots of
/// the row count only as copied, and only past [`ROW_SLOTS`], where their
/// vector grows: its owner charges them. `None` only for bytes
/// [`decode_row`] refuses.
pub(crate) fn row_built(b: &[u8]) -> Option<Built> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: ROW_DEPTH,
    };
    let n = usize::try_from(r.varint()?).ok()?;
    // Each slot takes a byte at least, so a greater count is damaged.
    if n > b.len() - r.at {
        return None;
    }
    let mut s = Built::default();
    if n > ROW_SLOTS {
        s.copied = size_of::<Value>() as u64 * n as u64;
    }
    for i in 0..n {
        if r.same(i)?.is_none() {
            let h = r.byte()?;
            r.built(h, 0, &mut s)?;
        }
    }
    Some(s)
}

/// Decodes a row [`encode_row`] or [`encode_shared_row`] wrote, which must take all of `b`. `None`
/// for malformed bytes.
pub(crate) fn decode_row(b: &[u8]) -> Option<Vec<Value>> {
    let mut r = Reader {
        b,
        at: 0,
        max_depth: ROW_DEPTH,
    };
    let n = usize::try_from(r.varint()?).ok()?;
    let mut row = Vec::with_capacity(n.min(ROW_SLOTS));
    for i in 0..n {
        let v = match r.same(i)? {
            Some(j) => Value::clone(&row[j]),
            None => r.value(0)?,
        };
        row.push(v);
    }
    (r.at == b.len()).then_some(row)
}

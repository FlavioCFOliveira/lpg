//! Tests of values and types (TS-21, rmp #30).

use std::cmp::Ordering;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, Zoned};
use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::decimal::Decimal;
use super::duration::tests::dur;
use super::spatial::{self, Point, Srid, distance};
use super::{
    IsoDuration, Value, ZonedDateTime, ZonedTime, key, lexical, record, temporal, total_cmp,
};
use crate::sync::Arc;
use crate::test_support::r#gen::values::{property_value, random_value, wide_number};
use crate::test_support::lpg_test;

fn zoned(text: &str) -> Value {
    Value::ZonedDateTime(Box::new(ZonedDateTime::new(text.parse::<Zoned>().unwrap())))
}

fn offset_zoned(dt: &str, offset: i32) -> Value {
    let dt: DateTime = dt.parse().unwrap();
    let offset = Offset::from_seconds(offset).unwrap();
    let ts = dt.to_zoned(TimeZone::fixed(offset)).unwrap().timestamp();
    Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(ts, offset)))
}

fn point(srid: Srid, c: &[f64]) -> Value {
    Value::Point(Box::new(Point::new(srid, c).unwrap()))
}

/// One value of every approved type (BR-GQL-002, user decision
/// 2026-10-07), nested ones included.
pub(crate) fn every_type() -> Vec<Value> {
    vec![
        Value::Null,
        Value::Bool(false),
        Value::Bool(true),
        Value::Int(0),
        Value::Int(-1),
        Value::Int(127),
        Value::Int(-129),
        Value::Int(40_000),
        Value::Int(i64::from(i32::MIN) - 1),
        Value::Int(i64::MAX),
        Value::Int(i64::MIN),
        Value::Float(0.5),
        Value::Float(-0.0),
        Value::Float(0.1),
        Value::Float(f64::INFINITY),
        Value::Float(f64::MIN_POSITIVE / 8.0),
        Value::Node(0),
        Value::Node(u64::MAX),
        Value::Edge(77_777),
        Value::Date(Date::new(-9999, 1, 1).unwrap()),
        Value::Date(Date::new(2026, 10, 8).unwrap()),
        Value::LocalTime(Time::new(23, 59, 59, 999_999_999).unwrap()),
        Value::LocalDateTime("2026-10-08T12:34:56.789".parse().unwrap()),
        Value::ZonedTime(ZonedTime {
            time: Time::new(8, 0, 0, 1).unwrap(),
            offset: -(3 * 3600 + 30 * 60),
        }),
        zoned("2026-07-01T12:00:00+01:00[Europe/Lisbon]"),
        zoned("2026-01-01T00:00:00+00:00[Europe/Lisbon]"),
        offset_zoned("2026-01-01T00:00:00", 5 * 3600 + 45 * 60),
        offset_zoned("2026-01-01T00:00:00", 0),
        dur(-27, 0, 0, 0),
        dur(0, 0, 3 * 86_400 + 5, 500),
        dur(0, 0, -1, 999_999_999),
        Value::string(""),
        Value::string("ação 🚀\0x"),
        Value::Bytes(Arc::from(&b"\0\xff\0"[..])),
        Value::Bytes(Arc::from(&[][..])),
        Value::List(Arc::from(vec![
            Value::Int(1),
            Value::string("a"),
            Value::List(Arc::from(vec![Value::Null])),
        ])),
        Value::Record(Arc::from(vec![
            (Arc::from("b"), Value::Int(2)),
            (Arc::from("a"), Value::Float(1.5)),
        ])),
        Value::Path(Arc::from(vec![1u64, 10, 2, 11, 3])),
        point(Srid::Cartesian2D, &[3.0, -4.5]),
        point(Srid::Cartesian3D, &[1.0, 2.0, 3.0]),
        point(Srid::Wgs84_2D, &[-9.1393, 38.7223]),
        point(Srid::Wgs84_3D, &[-9.1393, 38.7223, 120.5]),
        // One of each record tag 19 to 24, 26 and 27, at the ends of its range.
        Value::from(u128::from(u64::MAX)),
        Value::from(u128::MAX),
        Value::from(i128::MIN),
        Value::integer(UINT256_MAX).unwrap(),
        Value::integer(INT256_MIN).unwrap(),
        dec(0, 0),
        dec(-120, 2),
        dec(10i128.pow(38) - 1, 38),
        Value::float128("0.1").unwrap(),
        Value::float256("-1E70000").unwrap(),
    ]
}

/// 2^256 − 1 and −2^255.
const UINT256_MAX: &str =
    "115792089237316195423570985008687907853269984665640564039457584007913129639935";
const INT256_MIN: &str =
    "-57896044618658097711785492504343953926634992332820282019728792003956564819968";

/// The decimal `n × 10^-scale`.
fn dec(n: i128, scale: u16) -> Value {
    Decimal::new(n, scale).unwrap().into()
}

#[test]
fn a_value_is_24_bytes() {
    assert_eq!(std::mem::size_of::<Value>(), 24);
}

/// Every approved type round-trips through the record encoding, as a
/// property value and inside lists and records (FR-TYPE-001, FR-TYPE-002).
#[test]
fn every_type_round_trips_through_the_record_encoding() {
    let values = every_type();
    let props: Vec<(u64, Value)> = values
        .iter()
        .enumerate()
        .map(|(i, v)| (i as u64 * 3 + 1, v.clone()))
        .collect();
    let labels = [9u64, 2, 300_000, 2];
    let mut b = Vec::new();
    record::encode(&labels, &props, &mut b).unwrap();
    let (l, p) = record::decode(&b).unwrap();
    assert_eq!(l, vec![2, 9, 300_000]);
    assert_eq!(p, props);
    // Nested as one list.
    let mut b = Vec::new();
    record::encode(&[], &[(5, Value::List(values.clone().into()))], &mut b).unwrap();
    assert_eq!(
        record::decode(&b).unwrap().1,
        vec![(5, Value::List(values.into()))]
    );
    // The zoned date-time keeps its instant and zone name.
    let Value::ZonedDateTime(z) = &p[24].1 else {
        panic!("{:?}", p[24]);
    };
    assert_eq!(z.zone_name(), Some("Europe/Lisbon"));
    assert_eq!(
        z.zoned.timestamp(),
        "2026-07-01T11:00:00Z".parse::<Timestamp>().unwrap()
    );
    // Points keep their coordinates and SRID.
    for (srid, c) in [
        (Srid::Cartesian2D, vec![3.0, -4.5]),
        (Srid::Cartesian3D, vec![1.0, 2.0, 3.0]),
        (Srid::Wgs84_2D, vec![-9.1393, 38.7223]),
        (Srid::Wgs84_3D, vec![-9.1393, 38.7223, 120.5]),
    ] {
        let found = p.iter().find_map(|(_, v)| match v {
            Value::Point(q) if q.srid() == srid => Some(q.coords().to_vec()),
            _ => None,
        });
        assert_eq!(found, Some(c), "{}", srid.code());
    }
    // A repeated key keeps its last value; a NaN keeps its bits.
    let mut b = Vec::new();
    record::encode(
        &[],
        &[(1, Value::Int(1)), (1, Value::Float(f64::NAN))],
        &mut b,
    )
    .unwrap();
    let (_, p) = record::decode(&b).unwrap();
    assert!(matches!(p.as_slice(), [(1, Value::Float(f))] if f.is_nan()));
}

/// A zoned date-time before 1970 with a fractional second, offset-only and
/// named, round-trips through the record encoding, as do the extreme
/// instants (TS-21). jiff gives the fraction the instant's sign; the
/// record keeps floor seconds and nanoseconds in `0..1e9`.
#[test]
fn a_fractional_instant_before_1970_round_trips_through_the_record_encoding() {
    let min = Timestamp::MIN;
    let max = Timestamp::MAX;
    let utc = Offset::from_seconds(0).unwrap();
    for v in [
        offset_zoned("1969-12-31T23:59:59.5", 0),
        offset_zoned("1969-12-31T23:59:59.000000001", -3600),
        offset_zoned("1900-06-30T12:00:00.999999999", 3600),
        zoned("1969-12-31T23:59:59.5+00:00[UTC]"),
        zoned("1950-01-01T00:00:00.25+00:00[Europe/Lisbon]"),
        Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(min, utc))),
        Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(
            Timestamp::new(min.as_second() + 1, -1).unwrap(),
            utc,
        ))),
        Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(max, utc))),
    ] {
        let mut b = Vec::new();
        record::encode(&[], &[(1, v.clone())], &mut b).unwrap();
        assert_eq!(
            record::decode(&b),
            Some((vec![], vec![(1, v.clone())])),
            "{v:?}"
        );
    }
    // A non-canonical nanosecond field is rejected: 1e9 after a 0 second.
    let mut b = Vec::new();
    record::encode(&[], &[(1, offset_zoned("1970-01-01T00:00:00", 0))], &mut b).unwrap();
    let at = b.len() - 2; // [.., secs 0, nanos 0, offset 0]
    assert_eq!(&b[at - 1..], &[0, 0, 0]);
    let mut bad = b[..at].to_vec();
    bad.extend_from_slice(&[0x80, 0x94, 0xEB, 0xDC, 0x03, 0]); // varint 1e9
    assert!(record::decode(&bad).is_none());
}

lpg_test! {
    /// rmp #560: an INT64 or FLOAT64 property has the bytes of format version
    /// 4 (`src/types/record.rs` of crate 0.1.0): no label, the header, the
    /// key token, then the integer in the fewest of 0, 1, 2, 4 or 8 bytes that
    /// keep its sign, or the float in 4 bytes if they lose nothing, else in 8.
    fn a_number_in_a_record_has_the_bytes_of_version_4(ctx) {
        let bytes_of = |v: &Value| {
            let mut b = Vec::new();
            record::encode(&[], &[(1, v.clone())], &mut b).unwrap();
            b
        };
        // Written out by hand.
        for (i, want) in [
            (0, &[0x10_u8, 1][..]),
            (-1, &[0x11, 1, 0xFF]),
            (127, &[0x11, 1, 0x7F]),
            (128, &[0x12, 1, 0x80, 0]),
            (-32_769, &[0x13, 1, 0xFF, 0x7F, 0xFF, 0xFF]),
            (1 << 31, &[0x14, 1, 0, 0, 0, 0x80, 0, 0, 0, 0]),
        ] {
            assert_eq!(bytes_of(&Value::Int(i)), [&[0], want].concat(), "{i}");
        }
        let mut rng = ctx.stream("version 4");
        for _ in 0..20_000 {
            let i = rng.random::<i64>() >> rng.random_range(0..64);
            let full = i.to_le_bytes();
            let class = [0, 1, 2, 4, 8].iter().position(|&n: &usize| {
                let fill = if i < 0 { 0xFF } else { 0 };
                full[n..].iter().all(|&b| b == fill)
                    && if n == 0 { i == 0 } else { (full[n - 1] >= 0x80) == (i < 0) }
            });
            let class = class.unwrap();
            let want = [&[0, 2 << 3 | class as u8, 1], &full[..[0, 1, 2, 4, 8][class]]].concat();
            assert_eq!(bytes_of(&Value::Int(i)), want, "{i}");

            let f = f64::from_bits(rng.random());
            let f = if rng.random() { f } else { f64::from(f as f32) };
            let narrow = (f as f32).to_le_bytes();
            let want = if f64::from(f as f32).to_bits() == f.to_bits() {
                [&[0, 3 << 3 | 3, 1], &narrow[..]].concat()
            } else {
                [&[0, 3 << 3 | 4, 1], &f.to_le_bytes()[..]].concat()
            };
            assert_eq!(bytes_of(&Value::Float(f)), want, "{f:?}");
        }
    }
}

lpg_test! {
    /// Seeded random values round-trip through the record encoding: decoding
    /// succeeds and re-encoding gives the same bytes (TS-21).
    fn random_values_round_trip_through_the_record_encoding(ctx) {
        let mut rng = ctx.stream("values");
        for _ in 0..20_000 {
            let v = random_value(&mut rng, 0);
            let mut b = Vec::new();
            record::encode(&[], &[(1, v.clone())], &mut b).unwrap();
            let (_, p) = record::decode(&b).unwrap_or_else(|| panic!("{v:?} does not decode"));
            let mut again = Vec::new();
            record::encode(&[], &p, &mut again).unwrap();
            assert_eq!(again, b, "{v:?}");
        }
    }
}

/// Minimum-width payloads: small integers take one payload byte, a float
/// that a 32-bit float holds exactly takes four.
#[test]
fn payloads_take_their_minimum_width() {
    let size = |v: Value| {
        let mut b = Vec::new();
        record::encode(&[], &[(1, v)], &mut b).unwrap();
        b.len() - 1 // the label count
    };
    assert_eq!(size(Value::Int(0)), 2);
    assert_eq!(size(Value::Int(-100)), 3);
    assert_eq!(size(Value::Int(1 << 40)), 10);
    assert_eq!(size(Value::Float(0.5)), 6);
    assert_eq!(size(Value::Float(0.1)), 10);
    assert_eq!(size(Value::Bool(true)), 2);
}

lpg_test! {
    /// A reserved tag (BR-GQL-002), and truncated or malformed bytes, are
    /// format errors, never a panic.
    fn reserved_tags_and_malformed_records_are_rejected(ctx) {
        for tag in record::RESERVED {
            assert!(record::decode(&[0, tag << 3, 1, 0]).is_none(), "tag {tag}");
        }
        let mut b = Vec::new();
        record::encode(
            &[1, 2],
            &[(3, Value::string("abc")), (9, Value::Int(70_000))],
            &mut b,
        )
        .unwrap();
        for n in 0..b.len() {
            if n == 0 {
                continue;
            }
            // Every proper prefix that ends inside a field fails.
            let r = record::decode(&b[..n]);
            assert!(
                r.is_none() || r.as_ref().is_some_and(|(_, p)| p.len() < 2),
                "{n}"
            );
        }
        let mut rng = ctx.stream("values");
        for _ in 0..20_000 {
            let n = rng.random_range(0..24);
            let junk: Vec<u8> = (0..n).map(|_| rng.random()).collect();
            let _ = record::decode(&junk);
        }
    }
}

/// rmp #460: a ten-byte integer whose last byte holds more than the highest
/// bit is malformed, not the integer without the bits above 64.
#[test]
fn a_record_integer_of_more_than_64_bits_is_malformed() {
    let mut b = Vec::new();
    record::encode(&[u64::MAX], &[], &mut b).unwrap();
    assert_eq!(record::decode(&b), Some((vec![u64::MAX], vec![])));
    let last = b.iter().rposition(|x| *x == 1).unwrap();
    assert_eq!(b[last - 1], 0xFF);
    for wide in [2, 3, 0x7F] {
        b[last] = wide;
        assert_eq!(record::decode(&b), None, "{wide}");
    }
}

/// rmp #556: the layout of each number of format version 5: its tag, its length
/// class and its bytes, little-endian ([`record::UINT64`]).
#[test]
fn wide_numbers_have_the_record_layout_of_format_version_5() {
    // The label count, the header, the key 1, the payload.
    let of = |v: Value| {
        let mut b = Vec::new();
        record::encode(&[], &[(1, v)], &mut b).unwrap();
        assert_eq!((b[0], b[2]), (0, 1));
        (b[1] >> 3, b[1] & 7, b[3..].to_vec())
    };
    let ones = |n: usize| vec![0xFF; n];
    let end = |n: usize, last: u8| {
        let mut b = vec![0; n];
        b[n - 1] = last;
        b
    };
    let int = |text: &str| Value::integer(text).unwrap();
    assert_eq!(of(Value::from(1u128 << 63)), (19, 4, end(8, 0x80)));
    assert_eq!(of(Value::from(u128::from(u64::MAX))), (19, 4, ones(8)));
    assert_eq!(of(Value::from(1u128 << 127)), (20, 5, end(16, 0x80)));
    assert_eq!(of(Value::from(u128::MAX)), (20, 5, ones(16)));
    assert_eq!(of(Value::from(i128::MIN)), (21, 5, end(16, 0x80)));
    assert_eq!(of(int(UINT256_MAX)), (22, 6, ones(32)));
    assert_eq!(of(int(INT256_MIN)), (23, 6, end(32, 0x80)));
    // A decimal: the unscaled integer in the smallest class, then the scale.
    assert_eq!(of(dec(0, 3)), (24, 0, vec![3]));
    assert_eq!(of(dec(-120, 2)), (24, 1, vec![0x88, 2]));
    assert_eq!(of(dec(128, 0)), (24, 2, vec![0x80, 0, 0]));
    assert_eq!(of(dec(70_000, 1)), (24, 3, vec![0x70, 0x11, 1, 0, 1]));
    // 1.5 × 2^1024, one binade above FLOAT64, as binary128: exponent field
    // 1024 + 16383 = 0x43FF, fraction 0x8000…; as binary256, 2^16384 has the
    // field 16384 + 262143 = 0x43FFF.
    let two = |n: u32, times: u32| format!("{}", (num_bigint::BigInt::from(times) << (n - 1)));
    let v = Value::float128(&two(1024, 3)).unwrap();
    assert_eq!(
        of(v),
        (26, 5, [vec![0; 13], vec![0x80, 0xFF, 0x43]].concat())
    );
    let v = Value::float256(&two(16_384, 2)).unwrap();
    let mut want = vec![0; 32];
    // The field ends at bit 254 and its last bit is bit 236.
    let field = 0x43FFFu64 << 12;
    want[28..].copy_from_slice(&(field as u32).to_le_bytes());
    assert_eq!(of(v), (27, 6, want));
}

/// The number `v` as `n / 10^s × 2^e`, compared without the crate's own
/// comparison; `None` for an infinity and NaN.
fn ratio(v: &Value) -> Option<(num_bigint::BigInt, u32, i64)> {
    use super::numeric::Num;
    use num_bigint::BigInt;
    let wide = |w: &super::wide_float::WideFloat| {
        let n = BigInt::from(w.sig().clone());
        (if w.is_negative() { -n } else { n }, 0, w.exp())
    };
    Some(match v {
        Value::Int(i) => (BigInt::from(*i), 0, 0),
        Value::Float(f) if *f == 0.0 => (BigInt::from(0), 0, 0),
        Value::Float(f) => wide(&super::wide_float::WideFloat::from_f64(*f)?),
        Value::Numeric(n) => match &n.0 {
            Num::Int(n) => (n.clone(), 0, 0),
            Num::Decimal(d) => (BigInt::from(d.unscaled()), u32::from(d.scale()), 0),
            Num::Float(w) => wide(w),
        },
        _ => return None,
    })
}

lpg_test! {
    /// rmp #556, #560: the key of a number orders as the exact rational number
    /// does, computed here with big integers alone, and so does [`total_cmp`]:
    /// for pairs of numbers of every type, most of them near each other, equal
    /// numbers have equal keys whatever their type and scale, and an INT64 or
    /// FLOAT64 key has the bytes of format version 4.
    fn number_keys_order_as_the_exact_numbers(ctx) {
        use num_bigint::BigInt;
        let mut rng = ctx.stream("numbers");
        let number = |rng: &mut ChaCha8Rng| loop {
            let v = match rng.random_range(0..4) {
                0 => property_value(rng, 1),
                1 => property_value(rng, 2),
                _ => wide_number(rng),
            };
            // An exponent beyond 2^±20000 makes the big integers of `exact` slow.
            if ratio(&v).is_none_or(|(_, _, e)| e.abs() < 20_000) {
                return v;
            }
        };
        let exact = |a: &Value, b: &Value| -> Option<Ordering> {
            let ((n, s, e), (m, t, f)) = (ratio(a)?, ratio(b)?);
            let (n, m) = (n * BigInt::from(10).pow(t), m * BigInt::from(10).pow(s));
            let low = e.min(f);
            Some((n << (e - low)).cmp(&(m << (f - low))))
        };
        let (mut equal, mut other_type) = (0, 0);
        for _ in 0..60_000 {
            let a = number(&mut rng);
            // Another form of the same number, or one beside it, or any other.
            let b = match (rng.random_range(0..4), &a) {
                (0, Value::Int(i)) => dec(i128::from(*i) * 100, 2),
                (0, Value::Numeric(n)) => match n.as_decimal() {
                    Some(d) if d.scale() < 38 => d
                        .unscaled()
                        .checked_mul(10)
                        .and_then(|n| Decimal::new(n, d.scale() + 1))
                        .map_or_else(|| a.clone(), Value::from),
                    Some(d) => dec(d.unscaled() / 10, d.scale() - 1),
                    None => Value::Float(n.to_f64()),
                },
                (1, Value::Numeric(n)) => Value::Float(n.to_f64()),
                (1, Value::Float(f)) => Value::float256(&format!("{f:e}")).unwrap_or(Value::Float(*f)),
                _ => number(&mut rng),
            };
            let got = enc(&a).cmp(&enc(&b));
            assert_eq!(got, total_cmp(&a, &b), "{a:?} vs {b:?}");
            if let Some(want) = exact(&a, &b) {
                assert_eq!(got, want, "{a:?} vs {b:?}");
                equal += usize::from(want == Ordering::Equal);
                other_type += usize::from(
                    want == Ordering::Equal && super::lexical::type_name(&a) != super::lexical::type_name(&b),
                );
            }
        }
        assert!(equal > 5_000 && other_type > 500, "{equal} equal, {other_type} of two types");
        for _ in 0..20_000 {
            let kind = rng.random_range(1..3);
            let v = property_value(&mut rng, kind);
            assert_eq!(enc(&v), key_of_version_4(&v), "{v:?}");
        }
    }
}

/// The index key of an INT64 or a FLOAT64 as format version 4 wrote it (crate
/// 0.1.0, `src/types/key.rs`): group byte, class, biased exponent of the
/// leading bit, and the bits after it left-aligned in eight bytes, computed here
/// from the binary digits.
fn key_of_version_4(v: &Value) -> Vec<u8> {
    let group = enc(&Value::Int(0))[0];
    let (negative, digits, low) = match *v {
        Value::Int(i) => (i < 0, format!("{:b}", i.unsigned_abs()), 0),
        Value::Float(f) if f.is_nan() => return vec![group, 6],
        Value::Float(f) if f.is_infinite() => return vec![group, if f < 0.0 { 1 } else { 5 }],
        Value::Float(f) => {
            let (field, bits) = (f.to_bits() >> 52 & 0x7FF, f.to_bits() & ((1 << 52) - 1));
            let bits = if field == 0 { bits } else { bits | 1 << 52 };
            (f < 0.0, format!("{bits:b}"), field.max(1) as i32 - 1075)
        }
        _ => unreachable!("an INT64 or a FLOAT64"),
    };
    if digits == "0" {
        return vec![group, 3];
    }
    let exponent = (low + digits.len() as i32 - 1 + 1100) as u16;
    let mantissa = u64::from_str_radix(&format!("{:0<64}", &digits[1..]), 2).unwrap();
    let mut b = [&exponent.to_be_bytes()[..], &mantissa.to_be_bytes()].concat();
    if negative {
        b.iter_mut().for_each(|x| *x = !*x);
    }
    [vec![group, if negative { 2 } else { 4 }], b].concat()
}

/// A graph or table reference in a node or edge record, at the top or inside
/// a list or record, is malformed for the full decode and for each selective
/// one; a row holds both.
#[test]
fn a_graph_or_table_reference_in_a_record_is_malformed() {
    let graph = Value::Graph(7);
    let mut row = Vec::new();
    record::encode_row(std::slice::from_ref(&graph), &mut row).unwrap();
    assert_eq!(record::decode_row(&row), Some(vec![graph.clone()]));
    for v in [
        graph.clone(),
        Value::List([Value::Int(1), graph.clone()].into()),
        Value::Record([(Arc::from("a"), graph)].into()),
    ] {
        let mut b = Vec::new();
        record::encode(&[1], &[(3, v.clone())], &mut b).unwrap();
        assert_eq!(record::decode(&b), None, "{v:?}");
        assert_eq!(record::check(&b), None, "{v:?}");
        assert_eq!(record::decode_selected(&b, |_| &[]), None, "{v:?}");
    }
    // A table of no number that lives, as damage may write it (tag 29).
    for class in 0..=4u8 {
        let mut b = vec![0, 29 << 3 | class, 3];
        b.resize(3 + [0, 1, 2, 4, 8][usize::from(class)], 0xFF);
        assert_eq!(record::decode(&b), None, "class {class}");
        assert_eq!(record::check(&b), None, "class {class}");
        assert_eq!(record::decode_selected(&b, |_| &[]), None, "class {class}");
    }
}

/// Values round-trip through a record committed in a tree and read back
/// after a reopen (FR-TYPE-001, FR-TYPE-002).
#[test]
fn records_round_trip_after_commit_and_reopen() {
    use crate::tx::Isolation;
    use crate::tx::tests::{CAP, tuning};
    let d = crate::test_support::graph_dir();
    let props: Vec<(u64, Value)> = every_type()
        .into_iter()
        .enumerate()
        .map(|(i, v)| (i as u64, v))
        .collect();
    let mut b = Vec::new();
    record::encode(&[4, 1], &props, &mut b).unwrap();
    let t;
    {
        let e = crate::storage::engine::Engine::create_tuned(
            d.path(),
            crate::test_support::no_flush(),
            CAP,
            crate::test_support::OWNER,
            Arc::new(crate::obs::recording::RecordingSink::default()),
            tuning(),
        )
        .unwrap();
        t = e.create_trees(1).unwrap()[0];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.put(t, &7u64.to_be_bytes(), &b).unwrap();
        tx.commit().unwrap();
        e.close().unwrap();
    }
    let e = crate::tx::tests::reopen(d.path());
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let got = tx.get(t, &7u64.to_be_bytes()).unwrap().unwrap();
    tx.commit().unwrap();
    assert_eq!(record::decode(&got).unwrap(), (vec![1, 4], props));
    e.close().unwrap();
}

/// FR-TYPE-004: the Cartesian distance of (0, 0) and (3, 4) is 5; points
/// in different systems have none (null); WGS-84 distances equal constants
/// computed independently (Python `math`, from TS-21's formulas:
/// haversine with radius 6 378 140 m, and in 3D at the mean height,
/// combined with the height difference by Pythagoras).
#[test]
fn distances_follow_the_ts21_formulas() {
    let p = |s, c: &[f64]| Point::new(s, c).unwrap();
    let o = p(Srid::Cartesian2D, &[0.0, 0.0]);
    assert_eq!(distance(&o, &p(Srid::Cartesian2D, &[3.0, 4.0])), Some(5.0));
    assert_eq!(
        distance(
            &p(Srid::Cartesian3D, &[0.0, 0.0, 0.0]),
            &p(Srid::Cartesian3D, &[2.0, 3.0, 6.0])
        ),
        Some(7.0)
    );
    assert_eq!(distance(&o, &p(Srid::Wgs84_2D, &[0.0, 0.0])), None);
    assert_eq!(distance(&o, &p(Srid::Cartesian3D, &[0.0, 0.0, 0.0])), None);
    let close = |got: Option<f64>, want: f64| {
        let g = got.unwrap();
        assert!((g - want).abs() <= want * 1e-12, "{g} vs {want}");
    };
    let (lisbon, porto) = (
        p(Srid::Wgs84_2D, &[-9.1393, 38.7223]),
        p(Srid::Wgs84_2D, &[-8.6291, 41.1579]),
    );
    close(distance(&lisbon, &porto), 274_602.909_580_466_3);
    close(
        distance(
            &p(Srid::Wgs84_2D, &[0.0, 0.0]),
            &p(Srid::Wgs84_2D, &[180.0, 0.0]),
        ),
        20_037_517.767_567_202,
    );
    close(
        distance(
            &p(Srid::Wgs84_3D, &[-9.1393, 38.7223, 100.0]),
            &p(Srid::Wgs84_3D, &[-8.6291, 41.1579, 600.0]),
        ),
        274_618.433_573_905_2,
    );
    close(
        distance(
            &p(Srid::Wgs84_3D, &[151.2093, -33.8688, -50.0]),
            &p(Srid::Wgs84_3D, &[-0.1276, 51.5072, 8000.0]),
        ),
        17_023_582.192_560_054,
    );
}

/// The distance of two opposite points of the globe is half a great circle at
/// every latitude, also where rounding takes their haversine above 1.
#[test]
fn opposite_points_are_half_a_great_circle_apart() {
    let half = std::f64::consts::PI * spatial::EARTH_RADIUS;
    for tenth in -900..=900 {
        let lat = f64::from(tenth) / 10.0;
        let near = |srid, a: &[f64], b: &[f64]| {
            let (a, b) = (Point::new(srid, a).unwrap(), Point::new(srid, b).unwrap());
            let d = distance(&a, &b).unwrap();
            // The arc is as exact as the root of the rounding of 1 - h.
            assert!((d - half).abs() < 1.0, "latitude {lat}: {d}");
        };
        near(Srid::Wgs84_2D, &[0.0, lat], &[180.0, -lat]);
        near(Srid::Wgs84_3D, &[-90.0, lat, 0.0], &[90.0, -lat, 0.0]);
    }
}

fn enc(v: &Value) -> Vec<u8> {
    let mut b = Vec::new();
    key::encode(v, &mut b);
    b
}

lpg_test! {
    /// The byte order of the key encoding equals the approved total order
    /// ([`total_cmp`]) for 200 000 seeded pairs within and across groups, and
    /// for 100 000 composite keys of two or three values (TS-21, BR-GQL-002).
    fn key_bytes_sort_in_the_approved_order(ctx) {
        let mut rng = ctx.stream("values");
        let mut same_group = 0;
        for i in 0..200_000 {
            let a = random_value(&mut rng, 0);
            let b = if i % 2 == 0 {
                // Same group more often.
                let mut b = random_value(&mut rng, 0);
                for _ in 0..64 {
                    if b.group() == a.group() {
                        break;
                    }
                    b = random_value(&mut rng, 0);
                }
                b
            } else {
                random_value(&mut rng, 0)
            };
            same_group += usize::from(a.group() == b.group());
            let want = total_cmp(&a, &b);
            assert_eq!(total_cmp(&b, &a), want.reverse(), "{a:?} {b:?}");
            assert_eq!(enc(&a).cmp(&enc(&b)), want, "{a:?} vs {b:?}");
        }
        assert!(same_group > 80_000, "{same_group} pairs in one group");
        for _ in 0..100_000 {
            let n = rng.random_range(2..=3);
            let a: Vec<Value> = (0..n).map(|_| random_value(&mut rng, 1)).collect();
            let b: Vec<Value> = a
                .iter()
                .map(|v| {
                    if rng.random_range(0..3) == 0 {
                        random_value(&mut rng, 1)
                    } else {
                        v.clone()
                    }
                })
                .collect();
            let want = a
                .iter()
                .zip(&b)
                .map(|(x, y)| total_cmp(x, y))
                .find(|o| *o != Ordering::Equal)
                .unwrap_or(Ordering::Equal);
            assert_eq!(
                key::encode_all(&a).cmp(&key::encode_all(&b)),
                want,
                "{a:?} vs {b:?}"
            );
        }
    }
}

/// The approved order's fixed points (TS-21): groups in Neo4j's order with
/// NULL last; numbers by exact value across integers and floats; NaN above
/// every number; −0.0 equal to +0.0; strings by code point without
/// padding; trailing X'00' significant in byte strings; zoned values with
/// the same instant ordered by offset, offset-only before named.
#[test]
fn the_order_has_the_approved_fixed_points() {
    use Ordering::*;
    let c = |a: &Value, b: &Value| {
        let o = total_cmp(a, b);
        assert_eq!(enc(a).cmp(&enc(b)), o, "{a:?} {b:?}");
        o
    };
    let groups = [
        Value::Record(Arc::from(vec![])),
        Value::Node(9),
        Value::Edge(0),
        Value::List(Arc::from(vec![])),
        Value::Path(Arc::from(vec![0u64])),
        point(Srid::Cartesian2D, &[0.0, 0.0]),
        zoned("2026-01-01T00:00:00+00:00[UTC]"),
        Value::LocalDateTime("2026-01-01T00:00".parse().unwrap()),
        Value::Date(Date::new(2026, 1, 1).unwrap()),
        Value::ZonedTime(ZonedTime {
            time: Time::midnight(),
            offset: 0,
        }),
        Value::LocalTime(Time::midnight()),
        dur(0, 0, 0, 0),
        Value::string(""),
        Value::Bytes(Arc::from(&[][..])),
        Value::Bool(false),
        Value::Float(f64::NEG_INFINITY),
        Value::Null,
    ];
    for w in groups.windows(2) {
        assert_eq!(c(&w[0], &w[1]), Less, "{:?} < {:?}", w[0], w[1]);
    }
    assert_eq!(c(&Value::Int(3), &Value::Float(3.0)), Equal);
    assert_eq!(enc(&Value::Int(3)), enc(&Value::Float(3.0)));
    assert_eq!(c(&Value::Float(-0.0), &Value::Float(0.0)), Equal);
    assert_eq!(c(&Value::Int(0), &Value::Float(-0.0)), Equal);
    assert_eq!(
        c(&Value::Float(f64::INFINITY), &Value::Float(f64::NAN)),
        Less
    );
    assert_eq!(
        c(
            &Value::Int(i64::MAX),
            &Value::Float(9_223_372_036_854_775_808.0)
        ),
        Less
    );
    assert_eq!(
        c(
            &Value::Int((1 << 53) + 1),
            &Value::Float((1u64 << 53) as f64)
        ),
        Greater
    );
    assert_eq!(
        c(
            &Value::Int(-(1 << 53) - 1),
            &Value::Float(-((1u64 << 53) as f64))
        ),
        Less
    );
    assert_eq!(c(&Value::Int(2), &Value::Float(2.5)), Less);
    assert_eq!(c(&Value::Int(-3), &Value::Float(-2.5)), Less);
    assert_eq!(c(&Value::string("a"), &Value::string("a ")), Less);
    assert_eq!(c(&Value::string("z"), &Value::string("é")), Less);
    let bytes = |b: &[u8]| Value::Bytes(Arc::from(b));
    assert_eq!(c(&bytes(b"a"), &bytes(b"a\0")), Less);
    assert_eq!(c(&bytes(b"a\0"), &bytes(b"a\x01")), Less);
    assert_eq!(
        c(
            &offset_zoned("2026-01-01T01:00:00", 3600),
            &zoned("2026-01-01T00:00:00+00:00[UTC]")
        ),
        Greater
    );
    assert_eq!(
        c(
            &offset_zoned("2026-01-01T00:00:00", 0),
            &zoned("2026-01-01T00:00:00+00:00[UTC]")
        ),
        Less,
        "offset-only before named"
    );
    // Durations by average length: 1 month (2 629 746 s) is above 30 days.
    assert_eq!(c(&dur(1, 0, 0, 0), &dur(0, 0, 30 * 86_400, 0)), Greater);
    assert_eq!(c(&dur(1, 0, 0, 0), &dur(0, 0, 2_629_746, 0)), Greater);
}

/// TS-21 normalises zone names through the IANA links before ordering:
/// two names of one zone compare equal.
#[test]
fn zone_names_are_normalised_through_iana_links() {
    let n = temporal::normalize_zone;
    assert_eq!(n("Europe/Lisbon"), "Europe/Lisbon");
    // A link of tzdata 2026e (`Link Europe/Rome Europe/Vatican`) that the
    // host also installs as a zone file.
    assert_eq!(n("Europe/Vatican"), "Europe/Rome");
    let a = zoned("2026-01-01T01:00:00+01:00[Europe/Vatican]");
    let b = zoned("2026-01-01T01:00:00+01:00[Europe/Rome]");
    assert_eq!(total_cmp(&a, &b), Ordering::Equal);
    assert_eq!(enc(&a), enc(&b));
}

/// TS-21: the links are the crate's fixed table of the format version,
/// not the host's. IANA's default build links `Europe/Oslo` to
/// `Europe/Berlin`; Debian's `tzdata.zi`, built with `backzone`, has it as
/// a zone (`Z Europe/Oslo`), so a host-read table returned `Europe/Oslo`
/// here. The table is sorted for binary search and has no chain.
#[test]
fn zone_links_are_the_formats_fixed_table_not_the_hosts() {
    let n = temporal::normalize_zone;
    assert_eq!(n("Europe/Oslo"), "Europe/Berlin");
    assert_eq!(n("US/Eastern"), "America/New_York");
    assert_eq!(n("GMT"), "Etc/GMT");
    assert_eq!(n("No/Such_Zone"), "No/Such_Zone");
    let links = super::zone_links::LINKS;
    assert_eq!(links.len(), 253);
    assert!(
        links
            .windows(2)
            .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
    );
    assert!(links.iter().all(|(_, t)| n(t) == *t));
}

/// TS-21: a stored named zone keeps its name and offset when the host
/// lacks the zone, or when the host's rules give another offset at the
/// instant. The record decodes, formats and re-encodes to the same bytes,
/// and its key is the original's with the name changed.
#[test]
fn a_stored_zone_the_host_cannot_apply_keeps_its_name_and_offset() {
    let orig = zoned("2026-07-01T12:00:00+01:00[Europe/Lisbon]");
    let mut b = Vec::new();
    record::encode(&[], &[(1, orig.clone())], &mut b).unwrap();
    // Missing zone: the name patched to one no host has.
    let at = b
        .windows(13)
        .position(|w| w == b"Europe/Lisbon")
        .expect("the record holds the zone name");
    let mut missing = b.clone();
    missing[at..at + 13].copy_from_slice(b"Europe/Lisbox");
    // Other rules: the stored offset, the record's last field (zigzag
    // varint), patched from +01:00 to +00:30.
    let varint = |v: u64| {
        let mut o = Vec::new();
        crate::storage::btree::node::put_varint(&mut o, v);
        o
    };
    let (plus_one, plus_half) = (varint(7200), varint(3600));
    assert!(b.ends_with(&plus_one));
    let mut other = b[..b.len() - plus_one.len()].to_vec();
    other.extend_from_slice(&plus_half);
    for (bytes, name, offset) in [
        (&missing, "Europe/Lisbox", 3600),
        (&other, "Europe/Lisbon", 1800),
    ] {
        let (_, p) = record::decode(bytes).expect("the record decodes");
        let Value::ZonedDateTime(z) = &p[0].1 else {
            panic!("{p:?}");
        };
        assert_eq!(z.zone_name(), Some(name));
        assert_eq!(z.zoned.offset().seconds(), offset);
        assert_eq!(
            z.zoned.timestamp(),
            "2026-07-01T11:00:00Z".parse::<Timestamp>().unwrap()
        );
        let mut again = Vec::new();
        record::encode(&[], &p, &mut again).unwrap();
        assert_eq!(&again, bytes);
        let local = if offset == 3600 {
            "2026-07-01T12:00:00+01:00"
        } else {
            "2026-07-01T11:30:00+00:30"
        };
        assert_eq!(
            temporal::format(&p[0].1).unwrap(),
            format!("{local}[{name}]")
        );
    }
    let (_, p) = record::decode(&missing).unwrap();
    let k = enc(&p[0].1);
    let mut want = enc(&orig);
    let at = want
        .windows(13)
        .position(|w| w == b"Europe/Lisbon")
        .unwrap();
    want[at..at + 13].copy_from_slice(b"Europe/Lisbox");
    assert_eq!(k, want);
    // The host's own zone and offset: the value uses the zone.
    let (_, p) = record::decode(&b).unwrap();
    assert_eq!(p[0].1, orig);
}

lpg_test! {
    /// The Hilbert encoding is a bijection on small grids in 2D and 3D, and a
    /// Hilbert curve: consecutive indices are neighbouring cells. Random
    /// cells round-trip at the production widths, 30 and 20 bits per axis.
    fn hilbert_keys_are_a_bijection_along_a_continuous_curve(ctx) {
        for (dims, bits) in [(2usize, 4u32), (3, 3), (2, 1), (3, 1)] {
            let n = 1u64 << (dims as u32 * bits);
            let mut seen = vec![false; n as usize];
            let mut prev: Option<Vec<u32>> = None;
            for h in 0..n {
                let c = spatial::decode(h, dims, bits);
                assert!(c.iter().all(|&x| x < 1 << bits));
                assert_eq!(spatial::encode(&c, bits), h);
                let flat = c.iter().fold(0u64, |acc, &x| (acc << bits) | u64::from(x));
                assert!(!seen[flat as usize], "{c:?} twice");
                seen[flat as usize] = true;
                if let Some(p) = &prev {
                    let step: u32 = p.iter().zip(&c).map(|(a, b)| a.abs_diff(*b)).sum();
                    assert_eq!(step, 1, "{p:?} -> {c:?} at {h}");
                }
                prev = Some(c);
            }
            assert!(seen.iter().all(|&s| s));
        }
        let mut rng = ctx.stream("values");
        for (dims, bits) in [(2usize, 30u32), (3, 20)] {
            for _ in 0..10_000 {
                let c: Vec<u32> = (0..dims).map(|_| rng.random_range(0..1 << bits)).collect();
                let h = spatial::encode(&c, bits);
                assert!(h < 1 << 60);
                assert_eq!(spatial::decode(h, dims, bits), c);
            }
        }
    }
}

lpg_test! {
    /// For seeded boxes, the decomposed key ranges contain the key of every
    /// grid cell inside the box (checked by brute force), with an ample and
    /// a tight budget of ranges; the ranges are sorted and disjoint.
    fn box_ranges_cover_every_cell_of_the_box(ctx) {
        let mut rng = ctx.stream("values");
        for (dims, bits) in [(2usize, 5u32), (3, 4)] {
            for trial in 0..300 {
                let side = 1u32 << bits;
                let (mut lo, mut hi) = (Vec::new(), Vec::new());
                for _ in 0..dims {
                    let a = rng.random_range(0..side);
                    let b = rng.random_range(0..side);
                    lo.push(a.min(b));
                    hi.push(a.max(b));
                }
                let budget = if trial % 2 == 0 { 64 } else { 4 };
                let r = spatial::ranges(&lo, &hi, bits, budget);
                assert!(r.windows(2).all(|w| w[0].1 < w[1].0), "{r:?}");
                let total = 1u64 << (dims as u32 * bits);
                let mut covered = 0u64;
                for h in 0..total {
                    let c = spatial::decode(h, dims, bits);
                    let inside = (0..dims).all(|i| lo[i] <= c[i] && c[i] <= hi[i]);
                    let hit = r.iter().any(|&(a, b)| a <= h && h <= b);
                    if inside {
                        assert!(hit, "cell {c:?} key {h} outside {r:?}");
                    }
                    covered += u64::from(hit);
                }
                let cells: u64 = (0..dims).map(|i| u64::from(hi[i] - lo[i] + 1)).product();
                assert!(covered >= cells);
            }
        }
        // Points: a box between two WGS-84 points holds the key of a point
        // inside it; coordinates outside the extents clamp to the edge.
        let p = |c: &[f64]| Point::new(Srid::Wgs84_2D, c).unwrap();
        let r = spatial::box_ranges(&p(&[-10.0, 38.0]), &p(&[-8.0, 42.0])).unwrap();
        let k = spatial::key(&p(&[-9.1393, 38.7223]));
        assert!(r.iter().any(|&(a, b)| a <= k && k <= b));
        let old = Point::stored(Srid::Wgs84_2D, &[500.0, -100.0]).unwrap();
        assert_eq!(spatial::cells(&old), vec![(1 << 30) - 1, 0]);
    }
}

/// FR-TYPE-007: the offset `jiff` gives for a zone, from the operating
/// system's zone data, equals the output of `TZ=<zone> date +%z` at the
/// same instant.
#[test]
fn zone_offsets_equal_the_operating_systems() {
    let instants = [
        0i64,
        1_711_846_800,
        1_727_000_000,
        1_790_000_000,
        -1_000_000_000,
    ];
    for name in [
        "Europe/Lisbon",
        "America/New_York",
        "Asia/Kolkata",
        "Australia/Lord_Howe",
        "UTC",
    ] {
        let tz = temporal::zone(name).unwrap();
        for &t in &instants {
            let off = tz.to_offset(Timestamp::from_second(t).unwrap()).seconds();
            let out = std::process::Command::new("date")
                .env("TZ", name)
                .args(["-d", &format!("@{t}"), "+%z"])
                .output()
                .unwrap();
            let s = String::from_utf8(out.stdout).unwrap();
            let s = s.trim();
            let sign = if s.starts_with('-') { -1 } else { 1 };
            let want = sign
                * (s[1..3].parse::<i32>().unwrap() * 3600 + s[3..5].parse::<i32>().unwrap() * 60);
            assert_eq!(off, want, "{name} at {t}: {s}");
        }
    }
    assert!(temporal::zone("No/Such_Zone").is_none());
    // Names that the host may set to any zone (rmp #519).
    for name in ["localtime", "posixrules", "Localtime", "PosixRules"] {
        assert!(temporal::zone(name).is_none(), "{name}");
    }
}

/// FR-TYPE-006: the current timestamp comes from the system clock: it lies
/// between two `SystemTime::now()` reads around it.
#[test]
fn the_current_time_is_the_system_clock() {
    let ns = |t: std::time::SystemTime| {
        t.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i128
    };
    let before = ns(std::time::SystemTime::now());
    let now = temporal::now().as_nanosecond();
    let after = ns(std::time::SystemTime::now());
    assert!(before <= now && now <= after, "{before} {now} {after}");
}

/// Lexical forms (TS-21): ISO 8601 temporal text with a named zone in
/// brackets, ISO 8601 durations, `{srid, x, y[, z]}` points; each parses
/// back to the same value.
#[test]
fn lexical_forms_round_trip() {
    let cases = [
        (Value::Date(Date::new(2026, 10, 8).unwrap()), "2026-10-08"),
        (
            Value::LocalTime(Time::new(1, 2, 3, 400_000_000).unwrap()),
            "01:02:03.4",
        ),
        (
            Value::LocalDateTime("2026-10-08T01:02:03".parse().unwrap()),
            "2026-10-08T01:02:03",
        ),
        (
            Value::ZonedTime(ZonedTime {
                time: Time::new(1, 2, 3, 0).unwrap(),
                offset: -5400,
            }),
            "01:02:03-01:30",
        ),
        (
            zoned("2026-07-01T12:00:00+01:00[Europe/Lisbon]"),
            "2026-07-01T12:00:00+01:00[Europe/Lisbon]",
        ),
        (
            offset_zoned("2026-07-01T12:00:00", 19_800),
            "2026-07-01T12:00:00+05:30",
        ),
        (
            offset_zoned("2026-07-01T12:00:00", 0),
            "2026-07-01T12:00:00+00:00",
        ),
        (
            zoned("2026-07-01T12:00:00+00:00[UTC]"),
            "2026-07-01T12:00:00+00:00[UTC]",
        ),
        (dur(-27, 0, 0, 0), "P-2Y-3M"),
        (dur(0, 0, 0, 0), "PT0S"),
        (dur(1, -1, 0, 5), "P1M-1DT0.000000005S"),
        (dur(0, 0, 90_061, 500_000_000), "PT25H1M1.5S"),
        (dur(0, 0, -1, 0), "PT-1S"),
    ];
    for (v, text) in cases {
        assert_eq!(temporal::format(&v).as_deref(), Some(text));
        assert_eq!(temporal::parse(&v, text), Some(v.clone()), "{text}");
    }
    for p in [
        Point::new(Srid::Cartesian2D, &[1.5, -2.0]).unwrap(),
        Point::new(Srid::Wgs84_3D, &[-9.1393, 38.7223, 0.25]).unwrap(),
    ] {
        let text = p.lexical();
        assert_eq!(Point::parse(&text), Some(p), "{text}");
    }
    assert_eq!(
        Point::new(Srid::Cartesian2D, &[1.5, -2.0])
            .unwrap()
            .lexical(),
        "{srid: 7203, x: 1.5, y: -2.0}"
    );
    assert_eq!(Point::parse("{srid: 4326, x: 1, y: 2, z: 3}"), None);
}

/// Bit-level equality: floats and point coordinates by their bits, zoned
/// date-times by instant, offset and zone name.
fn bits_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Point(x), Value::Point(y)) => {
            x.srid() == y.srid()
                && x.coords()
                    .iter()
                    .zip(y.coords())
                    .all(|(p, q)| p.to_bits() == q.to_bits())
        }
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| bits_eq(p, q))
        }
        (Value::ZonedDateTime(x), Value::ZonedDateTime(y)) => {
            x.zoned.timestamp() == y.zoned.timestamp()
                && x.zoned.offset() == y.zoned.offset()
                && x.zone_name() == y.zone_name()
        }
        _ => a == b,
    }
}

/// A value with extreme fields, in and out of the record domain.
fn extreme_value(rng: &mut ChaCha8Rng, depth: u32) -> Value {
    let floats = [
        0.0,
        -0.0,
        f64::NAN,
        f64::from_bits(0xFFF8_0000_0000_0123),
        f64::INFINITY,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::MAX,
        16_777_217.0,
    ];
    let ints = [i64::MIN, i64::MAX, 0, -1, 127, 128, -129, 1 << 53];
    let offsets = [
        -93_599,
        93_599,
        93_600,
        -93_600,
        26 * 3600,
        i32::MIN,
        i32::MAX,
        0,
        19_800,
    ];
    let pick = |rng: &mut ChaCha8Rng, n: usize| rng.random_range(0..n);
    match rng.random_range(0..9) {
        0 => Value::Int(ints[pick(rng, ints.len())]),
        1 => Value::Float(floats[pick(rng, floats.len())]),
        2 => Value::ZonedTime(ZonedTime {
            time: Time::new(rng.random_range(0..24), 59, 59, 999_999_999).unwrap(),
            offset: offsets[pick(rng, offsets.len())],
        }),
        3 => {
            let s = [Timestamp::MIN, Timestamp::MAX, Timestamp::UNIX_EPOCH][pick(rng, 3)];
            let off = Offset::from_seconds([-93_599, 93_599, 0][pick(rng, 3)]).unwrap();
            Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(s, off)))
        }
        4 | 5 => {
            let n = [0, 1, 999_999_999][pick(rng, 3)];
            let mut int = || ints[pick(rng, ints.len())];
            dur(int(), int(), int(), n)
        }
        6 => {
            let srid = [Srid::Cartesian2D, Srid::Wgs84_3D][pick(rng, 2)];
            let c: Vec<f64> = (0..srid.dims())
                .map(|_| floats[pick(rng, floats.len())])
                .collect();
            Value::Point(Box::new(Point::stored(srid, &c).unwrap()))
        }
        7 if depth < 3 => Value::List(
            (0..rng.random_range(0..3))
                .map(|_| extreme_value(rng, depth + 1))
                .collect::<Vec<_>>()
                .into(),
        ),
        _ => Value::Node([0, u64::MAX][pick(rng, 2)]),
    }
}

/// Whether `v` is inside the record domain: zoned-time offsets within
/// ±93 599 s.
fn in_domain(v: &Value) -> bool {
    match v {
        Value::ZonedTime(z) => z.offset.unsigned_abs() <= 93_599,
        Value::List(items) => items.iter().all(in_domain),
        _ => true,
    }
}

lpg_test! {
    /// The record encoder and decoder accept the same domain (audit L1): every
    /// value the encoder accepts decodes back bit-identically and re-encodes to
    /// the same bytes, and the encoder rejects exactly the values outside the
    /// domain.
    fn the_record_encoder_accepts_exactly_what_the_decoder_accepts(ctx) {
        let mut rng = ctx.stream("values");
        for _ in 0..20_000 {
            let v = extreme_value(&mut rng, 0);
            let mut b = Vec::new();
            let encoded = record::encode(&[], &[(1, v.clone())], &mut b);
            assert_eq!(encoded.is_ok(), in_domain(&v), "{v:?}");
            if encoded.is_err() {
                assert_eq!(encoded, Err(record::TooLarge::Range), "{v:?}");
                continue;
            }
            let (_, p) = record::decode(&b).unwrap_or_else(|| panic!("{v:?} does not decode"));
            assert!(p.len() == 1 && bits_eq(&p[0].1, &v), "{v:?} -> {p:?}");
            let mut again = Vec::new();
            record::encode(&[], &p, &mut again).unwrap();
            assert_eq!(again, b, "{v:?}");
        }
    }
}

/// A parsed zoned-time offset outside ±93 599 s is rejected, not stored as
/// an undecodable record (audit L1).
#[test]
fn an_out_of_range_parsed_offset_is_rejected() {
    let dt = offset_zoned("2026-01-01T00:00:00", 0);
    let like = Value::ZonedTime(ZonedTime {
        time: Time::MIN,
        offset: 0,
    });
    for text in [
        "10:00:00+99:00",
        "10:00:00-26:00",
        "10:00:00+25:59:60",
        "10:00:00+2147483647:00",
        "10:00:00+05:99",
        "10:00:00+05:60",
        "10:00:00+05:00:60",
        "10:00:00-05:00:99",
        "10:00:00+26:00",
        "10:00:00+5:00",
        "10:00:00+05:+3",
    ] {
        assert_eq!(temporal::parse(&like, text), None, "{text}");
    }
    assert_eq!(
        temporal::parse(&like, "10:00:00-05:59:59"),
        Some(Value::ZonedTime(ZonedTime {
            time: Time::new(10, 0, 0, 0).unwrap(),
            offset: -21_599
        }))
    );
    assert_eq!(temporal::parse(&dt, "2026-01-01T00:00:00+05:60"), None);
    let max = temporal::parse(&like, "10:00:00+25:59:59").unwrap();
    let mut b = Vec::new();
    record::encode(&[], &[(1, max.clone())], &mut b).unwrap();
    assert_eq!(record::decode(&b), Some((vec![], vec![(1, max)])));
    assert_eq!(temporal::parse(&dt, "2026-01-01T00:00:00+99:00"), None);
}

/// Reading a duration reports overflow instead of wrapping or panicking
/// (audit L2). The limits are tested in `src/types/duration/tests.rs`.
#[test]
fn duration_overflow_is_rejected() {
    for text in [
        "P106751991167301D",
        "PT2562047788015216H",
        "PT153722867280912931M",
        "PT1M9223372036854775807S",
        "-P-106751991167300DT-15H-30M-8S",
        "P768614336404564651Y",
        "P9223372036854775808D",
        "P1000000000000000000000.5D",
    ] {
        assert_eq!(IsoDuration::parse(text), None, "{text}");
    }
    assert_eq!(
        IsoDuration::parse("P0DT0H0M9223372036854775807.999999999S"),
        IsoDuration::new(0, 0, i64::MAX, 999_999_999)
    );
}

/// `+`, `-` and `*` by an integer are exact: only the result must fit, not
/// the terms on the way to it (rmp #525).
#[test]
fn duration_arithmetic_checks_only_its_result() {
    let d = |seconds: i64, nanos: i64| IsoDuration::new(0, 0, seconds, nanos).unwrap();
    const HALF: i64 = 500_000_000;
    let min = d(i64::MIN, 0);
    let max = d(i64::MAX, 999_999_999);
    // 1.5 s, 2^53 times.
    let product = d(1, HALF).checked_mul(1 << 53);
    assert_eq!(product, Some(d(13_510_798_882_111_488, 0)));
    // -0.5 s is held as -1 s and half a second.
    assert_eq!(d(-1, HALF).checked_mul(i64::MIN), Some(d(1 << 62, 0)));
    assert_eq!(d(-1, HALF).checked_mul(i64::MAX), Some(d(-(1 << 62), HALF)));
    assert_eq!(d(-2, HALF).checked_mul(i64::MAX), None);
    assert_eq!(d(1, HALF).checked_mul(i64::MAX), None);
    assert_eq!(d(i64::MIN, HALF).checked_neg(), Some(d(i64::MAX, HALF)));
    assert_eq!(min.checked_neg(), None);
    assert_eq!(max.checked_neg(), Some(d(i64::MIN, 1)));
    // Half a second above the least, less half a second.
    let near = d(i64::MIN, HALF);
    assert_eq!(near.checked_add(d(-1, HALF)), Some(min));
    assert_eq!(near.checked_sub(d(0, HALF)), Some(min));
    assert_eq!(min.checked_sub(d(0, 1)), None);
    assert_eq!(max.checked_add(d(0, 1)), None);
    assert_eq!(max.checked_sub(d(i64::MAX, 0)), Some(d(0, 999_999_999)));
}

/// Whether `a` and `b` are the same value bit for bit: floats and point
/// coordinates by their bits (NaN payloads and −0.0 included), lists and
/// records element by element, record fields in their order.
fn identical(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| identical(p, q))
        }
        (Value::Record(x), Value::Record(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|((m, p), (n, q))| m == n && identical(p, q))
        }
        (Value::Point(x), Value::Point(y)) => {
            x.srid() == y.srid()
                && x.coords().len() == y.coords().len()
                && x.coords()
                    .iter()
                    .zip(y.coords())
                    .all(|(p, q)| p.to_bits() == q.to_bits())
        }
        (Value::ZonedDateTime(x), Value::ZonedDateTime(y)) => {
            x == y
                && x.zone_name() == y.zone_name()
                && x.zoned.offset() == y.zoned.offset()
                && x.zoned.timestamp() == y.zoned.timestamp()
        }
        _ => a == b,
    }
}

/// The values the row codec must keep bit for bit, beyond [`every_type`]:
/// NaN bit patterns (quiet, signalling, negative, with payloads, one that
/// a 32-bit float holds), subnormals, the extreme integers, nested lists
/// and records whose field order is not sorted, paths, zoned date-times
/// with a named zone and with an offset, and points with −0.0 and
/// subnormal coordinates.
pub(crate) fn codec_edge_values() -> Vec<Value> {
    let f = |bits: u64| Value::Float(f64::from_bits(bits));
    let rec = |fields: Vec<(&str, Value)>| {
        Value::Record(
            fields
                .into_iter()
                .map(|(n, v)| (Arc::from(n), v))
                .collect::<Vec<_>>()
                .into(),
        )
    };
    let list = |items: Vec<Value>| Value::List(items.into());
    vec![
        Value::Float(-0.0),
        Value::Float(0.0),
        f(0x7FF8_0000_0000_0000),
        f(0x7FF8_0000_0000_0001),
        f(0x7FF0_0000_0000_0001),
        f(0xFFF8_0000_0000_0000),
        f(0xFFF4_0000_DEAD_BEEF),
        f(0x7FFF_FFFF_FFFF_FFFF),
        f(1),
        f(0x000F_FFFF_FFFF_FFFF),
        f(0x8000_0000_0000_0001),
        Value::Float(f64::MIN_POSITIVE),
        Value::Float(f64::MAX),
        Value::Float(f64::NEG_INFINITY),
        Value::Int(i64::MIN),
        Value::Int(i64::MAX),
        Value::Int(-1),
        list(vec![
            list(vec![Value::Int(1), list(vec![]), Value::Null]),
            rec(vec![("z", Value::Float(-0.0)), ("a", list(vec![f(1)]))]),
        ]),
        rec(vec![
            ("b", Value::Int(2)),
            ("a", rec(vec![("y", Value::Null), ("x", Value::Bool(true))])),
            ("", Value::string("")),
        ]),
        Value::Path(Arc::from(&[7u64, 8, 9, 10, 11][..])),
        Value::Path(Arc::from(&[u64::MAX][..])),
        zoned("2026-10-25T01:30:00+00:00[Europe/Lisbon]"),
        zoned("1969-12-31T23:59:59.999999999-05:00[America/New_York]"),
        offset_zoned("1900-01-01T00:00:00.5", -(13 * 3600 + 59 * 60)),
        point(Srid::Cartesian2D, &[-0.0, f64::from_bits(1)]),
        point(Srid::Cartesian3D, &[1.5, -0.0, f64::MAX]),
        point(Srid::Wgs84_2D, &[-179.999, 89.999]),
    ]
}

lpg_test! {
    /// rmp #86: the row codec (`encode_value`, `decode_value`, `encode_row`,
    /// `decode_row`) round-trips every value variant bit for bit: the values
    /// of [`every_type`], [`codec_edge_values`] and 20 000 seeded random
    /// values, alone and as rows; a list nested 1 000 deep; every proper
    /// prefix of an encoded row is rejected.
    fn the_row_codec_round_trips_every_value_bit_for_bit(ctx) {
        let mut values = every_type();
        values.extend(codec_edge_values());
        let mut rng = ctx.stream("values");
        values.extend((0..20_000).map(|_| random_value(&mut rng, 0)));
        let mut deep = Value::Int(1);
        for _ in 0..1_000 {
            deep = Value::List(vec![deep].into());
        }
        values.push(deep);
        for v in &values {
            let mut b = Vec::new();
            record::encode_value(v, &mut b).unwrap();
            let (back, n) = record::decode_value(&b).unwrap_or_else(|| panic!("{v:?}"));
            assert_eq!(n, b.len(), "{v:?}");
            assert!(identical(v, &back), "{v:?} came back as {back:?}");
        }
        for row in values.chunks(7) {
            let mut b = Vec::new();
            record::encode_row(row, &mut b).unwrap();
            let back = record::decode_row(&b).unwrap();
            assert_eq!(back.len(), row.len());
            assert!(row.iter().zip(&back).all(|(a, b)| identical(a, b)));
        }
        let mut empty = Vec::new();
        record::encode_row(&[], &mut empty).unwrap();
        assert_eq!(record::decode_row(&empty), Some(Vec::new()));
        let row = codec_edge_values();
        let mut b = Vec::new();
        record::encode_row(&row, &mut b).unwrap();
        for n in 0..b.len() {
            assert!(record::decode_row(&b[..n]).is_none(), "prefix {n}");
        }
        let mut longer = b.clone();
        longer.push(0);
        assert!(record::decode_row(&longer).is_none(), "trailing bytes");
        // A damaged count of slots, whose size does not fit 64 bits.
        let mut count = vec![0xff; 8];
        count.push(0x21);
        assert!(record::decode_row(&count).is_none(), "a damaged count");
        assert!(record::row_built(&count).is_none(), "a damaged count");
        // The same with a list in its first slot, whose size is added to
        // that of the slots.
        count.extend([0x31, 1, 0, 0]);
        assert!(record::row_built(&count).is_none(), "a damaged count, a list");
    }
}

lpg_test! {
    /// rmp #659: a large value that several slots of a row share is written
    /// once and shared again when it is read, a small or an equal one that is
    /// not shared is written each time, and the size and what the row takes
    /// are measured so. Every proper prefix is rejected, and so is a slot that
    /// refers to itself or to a later one.
    fn a_shared_value_of_a_row_is_written_once(_ctx) {
        let text = Value::string(&"x".repeat(100));
        let large = [
            text.clone(),
            Value::Bytes(vec![7; 64].into()),
            Value::List(vec![text.clone(); 5].into()),
            Value::Record(vec![(Arc::from("a"), text.clone()); 2].into()),
            Value::Path(vec![1; 9].into()),
        ];
        let write = |row: &[Value]| {
            let mut b = Vec::new();
            record::encode_shared_row(row, &mut b).unwrap();
            assert_eq!(record::shared_row_size(row), b.len() as u64);
            let back = record::decode_row(&b).unwrap();
            assert_eq!(back.len(), row.len());
            assert!(row.iter().zip(&back).all(|(a, b)| identical(a, b)), "{row:?}: {back:?}");
            for n in 0..b.len() {
                assert!(record::decode_row(&b[..n]).is_none(), "prefix {n}");
            }
            (b, back)
        };
        for v in &large {
            let (one, _) = write(&[Value::Null, v.clone()]);
            let (b, back) = write(&[Value::Null, v.clone(), Value::Int(3), v.clone(), v.clone()]);
            assert_eq!(b.len(), one.len() + 2 + 2 * 2, "{v:?}");
            assert_eq!(record::row_built(&b), record::row_built(&one));
            let at = |i: usize| match &back[i] {
                Value::String(s) => Arc::as_ptr(s).cast::<u8>(),
                Value::Bytes(s) => Arc::as_ptr(s).cast(),
                Value::List(s) => Arc::as_ptr(s).cast(),
                Value::Record(s) => Arc::as_ptr(s).cast(),
                Value::Path(s) => Arc::as_ptr(s).cast(),
                v => panic!("{v:?}"),
            };
            assert_eq!((at(1), at(1)), (at(3), at(4)), "{v:?}");
        }
        let equal = [text, Value::string(&"x".repeat(100))];
        let short = Value::string("abc");
        for row in [&equal[..], &[short.clone(), short], &codec_edge_values()] {
            let mut plain = Vec::new();
            record::encode_row(row, &mut plain).unwrap();
            assert_eq!(write(row).0, plain);
        }
        for bad in [&[1, 30 << 3, 0][..], &[2, 0, 30 << 3, 1], &[2, 30 << 3, 1, 0]] {
            assert!(record::decode_row(bad).is_none(), "{bad:?}");
            assert!(record::row_built(bad).is_none(), "{bad:?}");
        }
        // No value holds such a slot.
        assert!(record::decode_value(&[30 << 3, 0]).is_none());
        assert!(record::decode_row(&[2, 0, 6 << 3 | 1, 1, 30 << 3, 0]).is_none());
    }
}

lpg_test! {
    /// rmp #411, #415: the size of a value's encoding, computed without it,
    /// is the length of what the encoder writes, and what a decoded value
    /// takes, computed from its encoding, is what the value holds: for every
    /// type, the edge values, 20 000 seeded random values, and values at the
    /// limits of each width of a number and of a length.
    fn the_sizes_of_an_encoding_equal_what_is_written_and_built(ctx) {
        let mut values = every_type();
        values.extend(codec_edge_values());
        let mut rng = ctx.stream("values");
        values.extend((0..20_000).map(|_| random_value(&mut rng, 0)));
        for bits in 0..64 {
            for n in [(1u64 << bits) - 1, 1 << bits] {
                values.extend([
                    Value::Int(n as i64),
                    Value::Int((n as i64).wrapping_neg()),
                    Value::Node(n),
                    Value::Edge(n),
                    Value::Path(vec![n, 0, n].into()),
                    dur(n as i64, 0, 0, 0),
                    dur(0, n as i64, 0, 0),
                    dur(0, 0, n as i64, 999_999_999),
                ]);
            }
        }
        for n in [0, 1, 127, 128, 255, 256, 65_535, 65_536] {
            let text = "x".repeat(n);
            values.extend([
                Value::string(&text),
                Value::Bytes(text.as_bytes().into()),
                Value::List(vec![Value::Int(1); n].into()),
                Value::Path(vec![300; n].into()),
                Value::Record(vec![(Arc::from(text.as_str()), Value::Null)].into()),
                Value::Record(vec![(Arc::from("a"), Value::Bool(true)); n].into()),
            ]);
        }
        let slot = size_of::<Value>() as u64;
        for v in &values {
            let mut b = Vec::new();
            record::encode_value(v, &mut b).unwrap();
            assert_eq!(record::value_size(v), b.len() as u64, "{v:?}");
            let mut k = Vec::new();
            key::encode(v, &mut k);
            assert_eq!(key::size(std::slice::from_ref(v)), k.len() as u64, "{v:?}");
            let (built, n) = record::value_built(&b).unwrap();
            assert_eq!(n, b.len(), "{v:?}");
            let held = crate::query::exec::value_bytes(v) as u64;
            assert_eq!(slot + built.bytes, held, "{v:?}");
            assert!(built.copied <= built.bytes, "{v:?}");
        }
        for row in values.chunks(7) {
            let mut b = Vec::new();
            record::encode_row(row, &mut b).unwrap();
            let held = row.iter().map(crate::query::exec::value_bytes).sum::<usize>() as u64;
            let built = record::row_built(&b).unwrap();
            assert_eq!(slot * row.len() as u64 + built.bytes, held);
        }
        // A value that cannot be encoded: the bytes before the failure.
        let refused = Value::List(
            vec![
                Value::Int(1),
                Value::ZonedTime(ZonedTime { time: Time::MIN, offset: i32::MAX }),
            ]
            .into(),
        );
        let mut b = Vec::new();
        assert!(record::encode_value(&refused, &mut b).is_err());
        assert_eq!(record::value_size(&refused), b.len() as u64);
    }
}

/// The sort key of `values` under `desc` (TS-20 Sort): each value's order
/// encoding, then `seq` in eight big-endian bytes.
fn sort_key(values: &[Value], desc: &[bool], seq: u64) -> Vec<u8> {
    let mut k = Vec::new();
    for (v, &d) in values.iter().zip(desc) {
        key::encode_order(v, d, &mut k);
    }
    k.extend_from_slice(&seq.to_be_bytes());
    k
}

lpg_test! {
    /// rmp #86: for 200 000 seeded pairs per direction, the byte order of the
    /// sort key (the key encoding, complemented for a descending key, then the
    /// sequence number) equals `sort_cmp`, ties broken by the sequence number;
    /// for 100 000 seeded pairs of composite keys of two or three values with
    /// mixed directions, it equals the `ORDER BY` order of the keys in turn.
    fn sort_keys_order_as_sort_cmp_in_both_directions(ctx) {
        use crate::query::expr::sort_cmp;
        let mut rng = ctx.stream("values");
        for desc in [false, true] {
            let mut ties = 0;
            for i in 0..200_000u64 {
                let a = random_value(&mut rng, 0);
                let b = match i % 4 {
                    // Equal values, so that the sequence number decides.
                    0 => a.clone(),
                    1 => {
                        let mut b = random_value(&mut rng, 0);
                        for _ in 0..64 {
                            if b.group() == a.group() {
                                break;
                            }
                            b = random_value(&mut rng, 0);
                        }
                        b
                    }
                    _ => random_value(&mut rng, 0),
                };
                let (sa, sb) = (rng.random_range(0..1_000u64), rng.random_range(0..1_000u64));
                let o = sort_cmp(&a, &b, desc);
                ties += usize::from(o == Ordering::Equal);
                let want = o.then(sa.cmp(&sb));
                let got = sort_key(std::slice::from_ref(&a), &[desc], sa).cmp(&sort_key(
                    std::slice::from_ref(&b),
                    &[desc],
                    sb,
                ));
                assert_eq!(got, want, "desc {desc}: {a:?} #{sa} vs {b:?} #{sb}");
            }
            assert!(ties >= 50_000, "{ties} ties");
        }
        for _ in 0..100_000 {
            let n = rng.random_range(2..=3);
            let desc: Vec<bool> = (0..n).map(|_| rng.random()).collect();
            let a: Vec<Value> = (0..n).map(|_| random_value(&mut rng, 1)).collect();
            let b: Vec<Value> = a
                .iter()
                .map(|v| {
                    if rng.random_range(0..3) == 0 {
                        random_value(&mut rng, 1)
                    } else {
                        v.clone()
                    }
                })
                .collect();
            let want = a
                .iter()
                .zip(&b)
                .zip(&desc)
                .map(|((x, y), &d)| sort_cmp(x, y, d))
                .find(|o| *o != Ordering::Equal)
                .unwrap_or(Ordering::Equal)
                .then(1u64.cmp(&2));
            assert_eq!(
                sort_key(&a, &desc, 1).cmp(&sort_key(&b, &desc, 2)),
                want,
                "{a:?} vs {b:?} {desc:?}"
            );
        }
    }
}

/// Checks [`record::decode_selected`], [`record::check`] and
/// [`record::property`] against [`record::decode`] on `b`, with a random
/// selection of keys below 40.
fn same_as_decode(b: &[u8], rng: &mut ChaCha8Rng) {
    let full = record::decode(b);
    let keys: Vec<u64> = (0..40).filter(|_| rng.random_bool(0.3)).collect();
    let mut seen = None;
    let sel = record::decode_selected(b, |l| {
        seen = Some(l.to_vec());
        &keys
    });
    assert_eq!(sel.is_some(), full.is_some(), "{b:?}");
    let checked = record::check(b);
    assert_eq!(checked.is_some(), full.is_some(), "{b:?}");
    let Some((labels, props)) = full else {
        return;
    };
    let (sl, sp) = sel.unwrap();
    assert_eq!(sl, labels);
    assert_eq!(seen.as_ref(), Some(&labels));
    let expected: Vec<_> = props.iter().filter(|(k, _)| keys.contains(k)).collect();
    let got: Vec<_> = sp.iter().collect();
    // Debug text: a NaN float equals itself there.
    assert_eq!(format!("{got:?}"), format!("{expected:?}"), "{b:?}");
    let at = checked.unwrap();
    assert_eq!(record::decode_labels(b), Some(labels));
    for k in 0..40 {
        let want = props
            .iter()
            .find(|(p, _)| *p == k)
            .map_or(Value::Null, |(_, v)| v.clone());
        let v = record::property(&b[at..], k).expect("checked bytes");
        assert_eq!(format!("{v:?}"), format!("{want:?}"), "key {k}: {b:?}");
    }
}

lpg_test! {
    /// rmp #243: the selective decodes accept exactly the records
    /// `record::decode` accepts (so a malformed property is still found
    /// where it is not built) and give its labels and values: records of
    /// every type, random records, their mutations (a changed, removed or
    /// inserted byte, a truncation) and random bytes.
    fn selective_decodes_accept_and_return_what_decode_does(ctx) {
        let mut rng = ctx.stream("records");
        let mut inputs: Vec<Vec<u8>> = Vec::new();
        let every: Vec<(u64, Value)> = every_type()
            .into_iter()
            .enumerate()
            .map(|(i, v)| (i as u64 % 40, v))
            .collect();
        let mut b = Vec::new();
        record::encode(&[4, 1], &every, &mut b).unwrap();
        inputs.push(b);
        for _ in 0..3_000 {
            let labels: Vec<u64> = (0..rng.random_range(0..4))
                .map(|_| rng.random_range(0..50))
                .collect();
            let props: Vec<(u64, Value)> = (0..rng.random_range(0..8))
                .map(|_| (rng.random_range(0..40), random_value(&mut rng, 0)))
                .collect();
            let mut b = Vec::new();
            if record::encode(&labels, &props, &mut b).is_err() {
                continue;
            }
            for _ in 0..4 {
                let mut m = b.clone();
                if m.is_empty() {
                    break;
                }
                let at = rng.random_range(0..m.len());
                match rng.random_range(0..4) {
                    0 => m[at] = rng.random(),
                    1 => {
                        m.remove(at);
                    }
                    2 => m.insert(at, rng.random()),
                    _ => m.truncate(at),
                }
                inputs.push(m);
            }
            inputs.push(b);
        }
        for _ in 0..5_000 {
            let n = rng.random_range(0..24);
            inputs.push((0..n).map(|_| rng.random()).collect());
        }
        // Two labels whose sum passes 64 bits (rmp #670).
        let mut overflow = vec![2];
        overflow.extend([0xFF; 9]);
        overflow.extend([1, 1]);
        assert!(record::decode(&overflow).is_none());
        inputs.push(overflow);
        let (mut ok, mut bad) = (0, 0);
        for b in &inputs {
            if record::decode(b).is_some() {
                ok += 1;
            } else {
                bad += 1;
            }
            same_as_decode(b, &mut rng);
        }
        // Both outcomes are exercised.
        assert!(ok > 3_000 && bad > 3_000, "{ok} accepted, {bad} rejected");
    }
}

/// Temporal texts of rmp #436 and the accepted forms of TS-21: the literal,
/// the text, and the value it states as `<type name>:<lexical form>`, or
/// `None` for a text that must be refused. A function and a typed text of
/// an import read the same value, if its type is theirs.
pub(crate) const STATED: &[(&str, &str, Option<&str>)] = &[
    // An offset, a zone or a time that a local value cannot hold.
    ("DATETIME", "2020-01-01T10:00+05:00[Europe/Berlin]", None),
    ("DATETIME", "2020-01-01T10:00[Mars/Phobos]", None),
    ("DATETIME", "2020-01-01T10:00+01:00[Mars/Phobos]", None),
    // Zones that the host chooses (rmp #519).
    ("DATETIME", "2020-01-01T10:00[localtime]", None),
    ("DATETIME", "2020-01-01T10:00Z[posixrules]", None),
    ("DATETIME", "2020-01-01T10:00[+01:00]", None),
    ("DATETIME", "2020-01-01T10:00[]", None),
    ("DATETIME", "2020-01-01T10:00[!Europe/Berlin]", None),
    (
        "DATETIME",
        "2020-01-01T10:00+01:00[Europe/Berlin][u-ca=hebrew]",
        None,
    ),
    ("DATETIME", "2020-01-01T10:00+01:00[u-ca=hebrew]", None),
    ("DATETIME", "9999-12-31T23:59:59-10:00", None),
    (
        "DATETIME",
        "2020-01-01T10:00+01",
        Some("ZONED DATETIME:2020-01-01T10:00:00+01:00"),
    ),
    (
        "DATETIME",
        "2020-01-01T10:00+0100",
        Some("ZONED DATETIME:2020-01-01T10:00:00+01:00"),
    ),
    (
        "DATETIME",
        "2020-01-01T10:00+01:00",
        Some("ZONED DATETIME:2020-01-01T10:00:00+01:00"),
    ),
    (
        "DATETIME",
        "2020-01-01T10:00-010030",
        Some("ZONED DATETIME:2020-01-01T10:00:00-01:00:30"),
    ),
    (
        "DATETIME",
        "2020-01-01T10:00Z",
        Some("ZONED DATETIME:2020-01-01T10:00:00+00:00"),
    ),
    (
        "DATETIME",
        "2020-01-01T10:00",
        Some("LOCAL DATETIME:2020-01-01T10:00:00"),
    ),
    (
        "DATETIME",
        "2020-01-01 10:00",
        Some("LOCAL DATETIME:2020-01-01T10:00:00"),
    ),
    (
        "DATETIME",
        "20200101T100000,5",
        Some("LOCAL DATETIME:2020-01-01T10:00:00.5"),
    ),
    (
        "DATETIME",
        "2020-W01-3T10",
        Some("LOCAL DATETIME:2020-01-01T10:00:00"),
    ),
    (
        "DATETIME",
        "2020-01-01",
        Some("LOCAL DATETIME:2020-01-01T00:00:00"),
    ),
    (
        "DATETIME",
        "-000044-03-15T10:00",
        Some("LOCAL DATETIME:-000044-03-15T10:00:00"),
    ),
    (
        "DATETIME",
        "2020-07-01T10:00[Europe/Berlin]",
        Some("ZONED DATETIME:2020-07-01T10:00:00+02:00[Europe/Berlin]"),
    ),
    (
        "DATETIME",
        "2020-07-01T10:00+0200[Europe/Berlin]",
        Some("ZONED DATETIME:2020-07-01T10:00:00+02:00[Europe/Berlin]"),
    ),
    // `Z` states the instant (RFC 9557).
    (
        "DATETIME",
        "2020-07-01T10:00Z[Europe/Berlin]",
        Some("ZONED DATETIME:2020-07-01T12:00:00+02:00[Europe/Berlin]"),
    ),
    // The two instants of a repeated local time, the first without an
    // offset; a skipped one, which no offset can name.
    (
        "DATETIME",
        "2020-10-25T02:30+02:00[Europe/Berlin]",
        Some("ZONED DATETIME:2020-10-25T02:30:00+02:00[Europe/Berlin]"),
    ),
    (
        "DATETIME",
        "2020-10-25T02:30+01:00[Europe/Berlin]",
        Some("ZONED DATETIME:2020-10-25T02:30:00+01:00[Europe/Berlin]"),
    ),
    (
        "DATETIME",
        "2020-10-25T02:30[Europe/Berlin]",
        Some("ZONED DATETIME:2020-10-25T02:30:00+02:00[Europe/Berlin]"),
    ),
    (
        "DATETIME",
        "2020-03-29T02:30[Europe/Berlin]",
        Some("ZONED DATETIME:2020-03-29T03:30:00+02:00[Europe/Berlin]"),
    ),
    ("DATETIME", "2020-03-29T02:30+01:00[Europe/Berlin]", None),
    // An offset with seconds is read rounded to the minute too, and is
    // written whole, as Neo4j writes it (rmp #623).
    (
        "DATETIME",
        "1800-01-01T00:00-00:37[Europe/Lisbon]",
        Some("ZONED DATETIME:1800-01-01T00:00:00-00:36:45[Europe/Lisbon]"),
    ),
    (
        "DATETIME",
        "1800-01-01T00:00-00:36:45[Europe/Lisbon]",
        Some("ZONED DATETIME:1800-01-01T00:00:00-00:36:45[Europe/Lisbon]"),
    ),
    ("DATETIME", "1800-01-01T00:00-00:36[Europe/Lisbon]", None),
    ("TIME", "12:30+01", Some("ZONED TIME:12:30:00+01:00")),
    ("TIME", "12:30+0100", Some("ZONED TIME:12:30:00+01:00")),
    ("TIME", "12:30+01:00", Some("ZONED TIME:12:30:00+01:00")),
    ("TIME", "12:30-00:00", Some("ZONED TIME:12:30:00+00:00")),
    ("TIME", "12:30Z", Some("ZONED TIME:12:30:00+00:00")),
    (
        "TIME",
        "12:30+01:00:30",
        Some("ZONED TIME:12:30:00+01:00:30"),
    ),
    ("TIME", "12:30+25:00", Some("ZONED TIME:12:30:00+25:00")),
    ("TIME", "12:30+26:00", None),
    ("TIME", "12:30+1", None),
    ("TIME", "12:30+01:0", None),
    ("TIME", "12:30+01:00[Europe/Berlin]", None),
    ("TIME", "12:30[Europe/Berlin]", None),
    ("TIME", "2020-01-01T12:30", None),
    ("TIME", "12:30", Some("LOCAL TIME:12:30:00")),
    ("TIME", "T12:30", Some("LOCAL TIME:12:30:00")),
    ("TIME", "1230", Some("LOCAL TIME:12:30:00")),
    ("TIME", "12", Some("LOCAL TIME:12:00:00")),
    (
        "TIME",
        "12:30:05.123456789",
        Some("LOCAL TIME:12:30:05.123456789"),
    ),
    ("TIME", "12:30:05.1234567891", None),
    ("TIME", "12:30:05.", None),
    ("TIME", "12:30.5", None),
    ("TIME", "12:3", None),
    ("TIME", "TT12:30", None),
    ("TIME", " 12:30", None),
    ("TIME", "", None),
    ("DATE", "2020-01-01T10:00+05:00", None),
    ("DATE", "2020-01-01T00:00", None),
    ("DATE", "2020-01-01[Europe/Berlin]", None),
    ("DATE", "2020-01-01+01:00", None),
    ("DATE", "2020-W01-03", None),
    ("DATE", "2020W0103", None),
    ("DATE", "2020-W01-8", None),
    ("DATE", "2020-W54", None),
    ("DATE", "2019-366", None),
    ("DATE", "2020-0101", None),
    ("DATE", "2020-02-30", None),
    ("DATE", "2020-", None),
    ("DATE", "02020-01-01", None),
    ("DATE", "-000000-01-01", None),
    ("DATE", "-2020-01-01", None),
    ("DATE", "-010000-01-01", None),
    ("DATE", "2020-Q2-1", None),
    ("DATE", "2020-01-01", Some("DATE:2020-01-01")),
    ("DATE", "+002020-01-01", Some("DATE:2020-01-01")),
    ("DATE", "-009999-01-01", Some("DATE:-009999-01-01")),
    ("DATE", "2020W013", Some("DATE:2020-01-01")),
    ("DATE", "2020-366", Some("DATE:2020-12-31")),
    ("DATE", "202002", Some("DATE:2020-02-01")),
    // No leap second and no hour 24.
    ("TIME", "23:59:60", None),
    ("TIME", "23:59:60+00:00", None),
    ("TIME", "24:00:00", None),
    ("DATETIME", "2020-01-01T23:59:60", None),
    ("DATETIME", "2016-12-31T23:59:60Z", None),
    ("DATETIME", "2020-01-01T24:00", None),
    // The sign of a component is the sign of its fraction.
    ("DURATION", "P1DT2H3M-4.5S", Some("DURATION:P1DT2H2M55.5S")),
    ("DURATION", "P1DT2H3M-0.5S", Some("DURATION:P1DT2H2M59.5S")),
    (
        "DURATION",
        "-P1DT2H3M-4.5S",
        Some("DURATION:P-1DT-2H-2M-55.5S"),
    ),
    ("DURATION", "PT-0.5S", Some("DURATION:PT-0.5S")),
    ("DURATION", "PT-1.5H", Some("DURATION:PT-1H-30M")),
    ("DURATION", "P1DT-2H3M4S", Some("DURATION:P1DT-1H-56M-56S")),
    ("DURATION", "P1DT2H3M4.-5S", None),
    ("DURATION", "P1DT2H3M4.+5S", None),
    ("DURATION", "P1Y+2M", Some("DURATION:P1Y2M")),
    ("DURATION", "PT+1S", Some("DURATION:PT1S")),
    ("DURATION", "P1Y-12M", Some("DURATION:PT0S")),
    ("DURATION", "P1Y", Some("DURATION:P1Y")),
    ("DURATION", "P14M", Some("DURATION:P1Y2M")),
    ("DURATION", "P0Y0MT1S", Some("DURATION:PT1S")),
    ("DURATION", "P1YT0S", Some("DURATION:P1Y")),
    ("DURATION", "P1W", Some("DURATION:P7D")),
    ("DURATION", "PT36H", Some("DURATION:PT36H")),
    ("DURATION", "PT1,5M", Some("DURATION:PT1M30S")),
    ("DURATION", "+PT1S", Some("DURATION:PT1S")),
    ("DURATION", "P1Y1D", Some("DURATION:P1Y1D")),
    ("DURATION", "P1M1.5D", Some("DURATION:P1M1DT12H")),
    (
        "DURATION",
        "P1Y2M3W4DT5H6M7.000000008S",
        Some("DURATION:P1Y2M25DT5H6M7.000000008S"),
    ),
    ("DURATION", "PT1.5H1M", None),
    ("DURATION", "P1.5DT1H", None),
    ("DURATION", "P1.5D", Some("DURATION:P1DT12H")),
    ("DURATION", "PT1.0000000001S", None),
    (
        "DURATION",
        "P2012-02-02T14:37:21.545",
        Some("DURATION:P2012Y2M2DT14H37M21.545S"),
    ),
    (
        "DURATION",
        "-P20120202T1437",
        Some("DURATION:P-2012Y-2M-2DT-14H-37M"),
    ),
    ("DURATION", "P2012-13-02", None),
    ("DURATION", "P2012-02-02T14:37.5", None),
    ("DURATION", "PT1S1M", None),
    ("DURATION", "PT1S1S", None),
    ("DURATION", "P1M1Y", None),
    ("DURATION", "P1DT", None),
    ("DURATION", "P", None),
    ("DURATION", "PT", None),
    ("DURATION", "P1S", None),
    ("DURATION", "PT1D", None),
    ("DURATION", "PT.5S", None),
    ("DURATION", "PT1.S", None),
    ("DURATION", "PT1", None),
    ("DURATION", "P1D ", None),
    // Not ISO 8601.
    ("DURATION", "1 day", None),
    ("DURATION", "1 day ago", None),
    ("DURATION", "5 years", None),
    ("DURATION", "2h30m", None),
    ("DURATION", "3 weeks", None),
    ("DURATION", "1 year 2 months", None),
];

/// The type names a text of the literal `literal` can have.
pub(crate) fn stated_types(literal: &str) -> &'static [&'static str] {
    match literal {
        "DATE" => &["DATE"],
        "TIME" => &["LOCAL TIME", "ZONED TIME"],
        "DATETIME" => &["LOCAL DATETIME", "ZONED DATETIME"],
        _ => &["DURATION"],
    }
}

/// rmp #436: a typed text, the form of every import, gives the value it
/// states or nothing.
#[test]
fn a_typed_temporal_text_is_the_value_it_states() {
    use lexical::{NoContents, TypeName};
    for (literal, text, want) in STATED {
        for t in stated_types(literal) {
            let got = lexical::parse(&TypeName::parse(t).unwrap(), text)
                .map(|v| lexical::annotated(&v, &NoContents));
            let want = want.filter(|w| w.starts_with(&format!("{t}:")));
            assert_eq!(got.as_deref(), want, "{t} of {text:?}");
        }
    }
}

/// A second reader of the temporal texts of TS-21, written from its
/// grammar alone: it matches the shape of a text, its digits replaced by
/// `0`, with the list of accepted shapes, and tries every place where the
/// parts of a text may meet.
mod stated {
    use super::*;

    fn shape(text: &str) -> String {
        let zero = |c: char| if c.is_ascii_digit() { '0' } else { c };
        text.chars().map(zero).collect()
    }

    /// The numbers of `widths` digits in the digits of `text`.
    fn numbers(text: &str, widths: &[usize]) -> Vec<i64> {
        let digits: String = text.chars().filter(char::is_ascii_digit).collect();
        let mut at = 0;
        let number = |w: &usize| {
            at += w;
            digits[at - w..at].parse().unwrap()
        };
        widths.iter().map(number).collect()
    }

    pub(super) fn date(text: &str) -> Option<Date> {
        let civil = |n: &[i64], sign: i64| {
            Date::new(i16::try_from(sign * n[0]).ok()?, n[1] as i8, n[2] as i8).ok()
        };
        let first = Date::new(1, 1, 1).unwrap();
        match shape(text).as_str() {
            "0000-00-00" | "00000000" => civil(&numbers(text, &[4, 2, 2]), 1),
            "+000000-00-00" | "+0000000000" => civil(&numbers(text, &[6, 2, 2]), 1),
            "-000000-00-00" | "-0000000000" if !text.starts_with("-000000") => {
                civil(&numbers(text, &[6, 2, 2]), -1)
            }
            "0000-00" | "000000" => {
                let n = numbers(text, &[4, 2]);
                civil(&[n[0], n[1], 1], 1)
            }
            "0000" => civil(&[numbers(text, &[4])[0], 1, 1], 1),
            "0000-000" | "0000000" => {
                let n = numbers(text, &[4, 3]);
                let year = first.with().year(n[0] as i16).build().ok()?;
                let day = year.checked_add(jiff::Span::new().days(n[1] - 1)).ok()?;
                (n[1] >= 1 && day.year() == year.year()).then_some(day)
            }
            s @ ("0000-W00" | "0000W00" | "0000-W00-0" | "0000W000") => {
                let day = if s.ends_with("W00") {
                    1
                } else {
                    numbers(text, &[4, 2, 1])[2]
                };
                let n = numbers(text, &[4, 2]);
                // The Monday of week 1 is in the week of 4 January.
                let fourth = Date::new(n[0] as i16, 1, 4).ok()?;
                let monday = i64::from(fourth.weekday().to_monday_zero_offset());
                let days = (n[1] - 1) * 7 + day - 1 - monday;
                let d = fourth.checked_add(jiff::Span::new().days(days)).ok()?;
                let ok = (1..=7).contains(&day)
                    && n[1] >= 1
                    && i64::from(d.iso_week_date().year()) == n[0];
                ok.then_some(d)
            }
            _ => None,
        }
    }

    fn time(text: &str) -> Option<Time> {
        let (clock, nanos) = match text.split_once(['.', ',']) {
            None => (text, 0),
            Some((c, f)) => {
                let digits = (1..=9).contains(&f.len()) && shape(f).bytes().all(|b| b == b'0');
                if !digits || !matches!(shape(c).as_str(), "00:00:00" | "000000") {
                    return None;
                }
                (
                    c,
                    f.parse::<i32>().unwrap() * 10_i32.pow(9 - f.len() as u32),
                )
            }
        };
        let widths = match shape(clock).as_str() {
            "00" => 1,
            "00:00" | "0000" => 2,
            "00:00:00" | "000000" => 3,
            _ => return None,
        };
        let mut n = numbers(clock, &[2, 2, 2][..widths]);
        n.resize(3, 0);
        if n[0] > 23 || n[1] > 59 || n[2] > 59 {
            return None;
        }
        Time::new(n[0] as i8, n[1] as i8, n[2] as i8, nanos).ok()
    }

    fn offset(text: &str) -> Option<i64> {
        if matches!(text, "Z" | "z") {
            return Some(0);
        }
        let sign = if text.starts_with('-') { -1 } else { 1 };
        let widths = match shape(text.get(1..)?).as_str() {
            "00" => 1,
            "00:00" | "0000" => 2,
            "00:00:00" | "000000" => 3,
            _ => return None,
        };
        let mut n = numbers(text, &[2, 2, 2][..widths]);
        n.resize(3, 0);
        let ok = text.starts_with(['+', '-']) && n[0] <= 25 && n[1] <= 59 && n[2] <= 59;
        ok.then_some(sign * (n[0] * 3600 + n[1] * 60 + n[2]))
    }

    /// Every way to split `text` before one of its characters.
    fn splits(text: &str) -> impl Iterator<Item = (&str, &str)> {
        text.char_indices().map(|(i, _)| text.split_at(i))
    }

    fn zoned_time(text: &str) -> Option<Value> {
        let text = text.strip_prefix(['T', 't']).unwrap_or(text);
        if let Some(t) = time(text) {
            return Some(Value::LocalTime(t));
        }
        splits(text).find_map(|(t, o)| {
            Some(Value::ZonedTime(ZonedTime {
                time: time(t)?,
                offset: offset(o)? as i32,
            }))
        })
    }

    fn datetime(text: &str) -> Option<Value> {
        let zoned = |ts, o: i64| {
            let o = Offset::from_seconds(o as i32).unwrap();
            Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(ts, o)))
        };
        // The instant of the local time `dt` at offset `o`, if jiff has it.
        let instant = |dt: DateTime, o: i64| {
            let unix = dt.duration_since(DateTime::constant(1970, 1, 1, 0, 0, 0, 0));
            let nanos = unix.as_nanos() - i128::from(o) * 1_000_000_000;
            Timestamp::from_nanosecond(nanos).ok()
        };
        if let Some((local, name)) = text.strip_suffix(']').and_then(|t| t.split_once('[')) {
            let tz = TimeZone::get(name).ok()?;
            let z = match datetime(local)? {
                Value::LocalDateTime(dt) => dt.to_zoned(tz).ok()?,
                Value::ZonedDateTime(z) => {
                    let dt = z.zoned.datetime();
                    let there = z.zoned.timestamp().to_zoned(tz);
                    if there.datetime() != dt && !local.ends_with(['Z', 'z']) {
                        return None;
                    }
                    there
                }
                _ => return None,
            };
            return Some(Value::ZonedDateTime(Box::new(ZonedDateTime::new(z))));
        }
        if let Some(d) = date(text) {
            return Some(Value::LocalDateTime(d.to_datetime(Time::midnight())));
        }
        splits(text).find_map(|(d, rest)| {
            let d = date(d)?;
            match zoned_time(rest.strip_prefix(['T', 't', ' '])?).filter(|_| {
                // Only one separator.
                !rest[1..].starts_with(['T', 't'])
            })? {
                Value::LocalTime(t) => Some(Value::LocalDateTime(d.to_datetime(t))),
                Value::ZonedTime(z) => {
                    let o = i64::from(z.offset);
                    Some(zoned(instant(d.to_datetime(z.time), o)?, o))
                }
                _ => None,
            }
        })
    }

    /// The date form of a duration, `P<date>[T<time>]`.
    fn dated(day: &str, time: Option<&str>) -> Option<[i64; 4]> {
        if !matches!(shape(day).as_str(), "0000-00-00" | "00000000") {
            return None;
        }
        let d = numbers(day, &[4, 2, 2]);
        let mut t = vec![0; 3];
        let mut nanos = 0;
        if let Some(time) = time {
            let (clock, fraction) = match time.split_once(['.', ',']) {
                None => (time, None),
                Some((c, f)) => (c, Some(f)),
            };
            let widths = match shape(clock).as_str() {
                "00" => 1,
                "00:00" | "0000" => 2,
                "00:00:00" | "000000" => 3,
                _ => return None,
            };
            t = numbers(clock, &[2, 2, 2][..widths]);
            t.resize(3, 0);
            if let Some(f) = fraction {
                let digits = (1..=9).contains(&f.len()) && shape(f).bytes().all(|b| b == b'0');
                if widths < 3 || !digits {
                    return None;
                }
                nanos = format!("{f:0<9}").parse().unwrap();
            }
        }
        let ok = d[1] <= 12 && d[2] <= 31 && t[0] <= 24 && t[1] <= 60 && t[2] <= 60;
        ok.then_some([
            d[0] * 12 + d[1],
            d[2],
            t[0] * 3600 + t[1] * 60 + t[2],
            nanos,
        ])
    }

    fn duration(text: &str) -> Option<Value> {
        let sign = if text.starts_with('-') { -1 } else { 1 };
        let body = text.strip_prefix(['+', '-']).unwrap_or(text);
        let body = body.strip_prefix(['P', 'p'])?.to_ascii_uppercase();
        let (day, time) = match body.split_once('T') {
            Some((_, "")) => return None,
            Some((d, t)) => (d, Some(t)),
            None => (&*body, None),
        };
        let signed = |[m, d, s, n]: [i64; 4]| {
            let [m, d, s, n] = [m, d, s, n].map(|x| x.checked_mul(sign));
            Some(IsoDuration::new(m?, d?, s?, n?)?.into())
        };
        if let Some(parts) = dated(day, time) {
            return signed(parts);
        }
        let mut sums = [0i64; 4];
        let mut fraction = None;
        let mut any = false;
        for (part, letters) in [(day, "YMWD"), (time.unwrap_or(""), "HMS")] {
            let mut left = letters;
            for t in part.split_inclusive(|c: char| c.is_ascii_alphabetic()) {
                if fraction.is_some() {
                    return None;
                }
                any = true;
                let (number, letter) = t.split_at_checked(t.len() - 1)?;
                left = &left[left.find(letter)? + 1..];
                let (whole, part) = match number.split_once(['.', ',']) {
                    None => (number, None),
                    Some((w, f)) => (w, Some(f)),
                };
                let digits = whole.strip_prefix(['-', '+']).unwrap_or(whole);
                let all = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                if !all(digits) || !part.is_none_or(all) {
                    return None;
                }
                let (sum, size) = match (letters, letter) {
                    ("YMWD", "Y") => (0, 12),
                    ("YMWD", "M") => (0, 1),
                    (_, "W") => (1, 7),
                    (_, "D") => (1, 1),
                    (_, "H") => (2, 3600),
                    (_, "M") => (2, 60),
                    _ => (2, 1),
                };
                match part {
                    Some(f) if letter == "S" => {
                        if f.len() > 9 {
                            return None;
                        }
                        let n: i64 = format!("{f:0<9}").parse().unwrap();
                        sums[3] = if whole.starts_with('-') { -n } else { n };
                        fraction = Some((3, 0.0));
                    }
                    Some(f) => {
                        let n: f64 = format!("{whole}.{f}").parse().unwrap();
                        fraction = Some((sum, n * f64::from(size)));
                        continue;
                    }
                    None => {}
                }
                let n = whole.parse::<i64>().ok()?.checked_mul(i64::from(size))?;
                sums[sum] = sums[sum].checked_add(n)?;
            }
        }
        match fraction {
            _ if !any => None,
            Some((sum @ 0..3, part)) => {
                // The carry of the fraction is the one of the crate, which
                // the results of Neo4j test.
                let mut parts = sums.map(|n| n as f64);
                parts[sum] += part;
                let d = IsoDuration::from_floats(parts)?;
                signed([d.months(), d.days(), d.seconds(), d.nanos().into()])
            }
            _ => signed(sums),
        }
    }

    /// The value of type `t` that `text` states.
    pub(super) fn value(t: &str, text: &str) -> Option<Value> {
        let v = match t {
            "DATE" => Value::Date(date(text)?),
            "LOCAL TIME" | "ZONED TIME" => zoned_time(text)?,
            "LOCAL DATETIME" | "ZONED DATETIME" => datetime(text)?,
            _ => duration(text)?,
        };
        (lexical::TypeName::of(&v).to_string() == t).then_some(v)
    }
}

lpg_test! {
    /// rmp #436: every temporal value reads back from its text; its text
    /// with one character changed, added or removed is refused, or read as
    /// what it states, as a second reader of the same grammar finds it.
    fn a_changed_temporal_text_is_refused_or_read_as_what_it_states(ctx) {
        let mut rng = ctx.stream("texts");
        const CHARS: &[u8] = b"0123456789012345678901234567890123456789+-+-::..,TtZz PpYMWDHS[]/a\0";
        let types = ["DATE", "LOCAL TIME", "ZONED TIME", "LOCAL DATETIME", "ZONED DATETIME",
            "DURATION"];
        let same = |a: &Option<Value>, b: &Option<Value>| match (a, b) {
            (Some(a), Some(b)) => bits_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let (mut texts, mut read, mut changed) = (0, 0, 0);
        while texts < 4_000 {
            let v = random_value(&mut rng, 2);
            let t = lexical::TypeName::of(&v);
            let name = t.to_string();
            if !types.contains(&name.as_str()) {
                continue;
            }
            texts += 1;
            let text = lexical::lexical(&v);
            for r in [lexical::parse(&t, &text), stated::value(&name, &text)] {
                assert!(same(&r, &Some(v.clone())), "{name} {text}: {r:?}");
            }
            for _ in 0..12 {
                let mut b = text.clone().into_bytes();
                let c = CHARS[rng.random_range(0..CHARS.len())];
                let i = rng.random_range(0..b.len());
                match rng.random_range(0..4) {
                    0 => b.insert(i, c),
                    1 => { b.remove(i); }
                    _ => b[i] = c,
                }
                let new = String::from_utf8(b).unwrap();
                for u in types {
                    let got = lexical::parse(&lexical::TypeName::parse(u).unwrap(), &new);
                    let want = stated::value(u, &new);
                    assert!(same(&got, &want), "{u} {new:?} (from {text:?}): {got:?}, stated {want:?}");
                    read += usize::from(got.is_some());
                    changed += usize::from(got.is_some_and(|g| !same(&Some(g), &Some(v.clone()))));
                }
            }
        }
        // Many changed texts state another value, so the check is not empty.
        assert!(read > 2_000 && changed > 1_000, "{read} read, {changed} of another value");
    }
}

/// rmp #439: [`Point::new`] refuses a coordinate that is not finite and a
/// latitude outside −90 to 90; the text of such a point is refused too; a
/// stored one decodes as it was.
#[test]
fn an_impossible_point_is_not_made_but_decodes() {
    for (srid, c) in [
        (Srid::Cartesian2D, vec![f64::NAN, 0.0]),
        (Srid::Cartesian3D, vec![0.0, 0.0, f64::NEG_INFINITY]),
        (Srid::Wgs84_2D, vec![f64::INFINITY, 0.0]),
        (Srid::Wgs84_2D, vec![0.0, 90.0_f64.next_up()]),
        (Srid::Wgs84_3D, vec![0.0, -95.0, 1.0]),
    ] {
        assert_eq!(Point::new(srid, &c), None, "{srid:?} {c:?}");
        let old = Value::Point(Box::new(Point::stored(srid, &c).unwrap()));
        let text = lexical::lexical(&old);
        assert_eq!(
            lexical::parse(&lexical::TypeName::Point, &text),
            None,
            "{text}"
        );
        let mut b = Vec::new();
        record::encode(&[], &[(1, old.clone())], &mut b).unwrap();
        let (_, back) = record::decode(&b).unwrap();
        assert!(identical(&back[0].1, &old), "{text}: {back:?}");
    }
    // One coordinate too few, or too many.
    assert_eq!(Point::new(Srid::Wgs84_3D, &[0.0, 0.0]), None);
    assert_eq!(Point::new(Srid::Wgs84_2D, &[0.0, 0.0, 0.0]), None);
    let p = Point::new(Srid::Wgs84_3D, &[-190.5, -90.0, 7.0]).unwrap();
    assert_eq!(p.coords(), [169.5, -90.0, 7.0]);
    assert_eq!(
        Point::new(Srid::Cartesian2D, &[-190.5, 91.0])
            .unwrap()
            .coords(),
        [-190.5, 91.0]
    );
}

/// A longitude of zero has no sign, as in Neo4j; the other coordinates keep
/// theirs (rmp #491).
#[test]
fn a_longitude_of_zero_has_no_sign() {
    for srid in [Srid::Wgs84_2D, Srid::Wgs84_3D] {
        for lon in [-0.0, 0.0, -360.0, 360.0, -720.0] {
            let c = [lon, -0.0, -0.0];
            let p = Point::new(srid, &c[..srid.dims()]).unwrap();
            assert_eq!(p.coords()[0].to_bits(), 0.0f64.to_bits(), "{srid:?} {lon}");
            assert!(p.coords()[1..].iter().all(|x| x.is_sign_negative()));
        }
    }
    let p = Point::new(Srid::Cartesian2D, &[-0.0, -0.0]).unwrap();
    assert!(p.coords().iter().all(|x| x.is_sign_negative()));
}

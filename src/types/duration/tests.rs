//! Tests of durations (rmp #451). The rules are tested against Neo4j's
//! results through GQL, in `src/query/exec/duration_tests.rs`.

use super::*;
use crate::types::{Value, record, total_cmp};

/// The stored duration of these components as a value.
pub(crate) fn dur(months: i64, days: i64, seconds: i64, nanos: i64) -> Value {
    IsoDuration::stored(months, days, seconds, u32::try_from(nanos).unwrap())
        .unwrap()
        .into()
}

/// The limits of [`IsoDuration::new`]: each component at its own, and the
/// average length of all of them together, at the last value inside and
/// the first outside.
#[test]
fn a_duration_out_of_range_is_refused() {
    let (months, days) = (i64::MAX / MONTH_SECONDS, i64::MAX / DAY_SECONDS);
    for (m, d, s, n, inside) in [
        (months, 0, 0, 0, true),
        (months + 1, 0, 0, 0, false),
        (-months, 0, 0, 0, true),
        (-months - 1, 0, 0, 0, false),
        (0, days, 0, 0, true),
        (0, days + 1, 0, 0, false),
        (0, days, i64::MAX % DAY_SECONDS, 999_999_999, true),
        (0, days, i64::MAX % DAY_SECONDS + 1, 0, false),
        (0, 0, i64::MAX, 999_999_999, true),
        (0, 0, i64::MAX, SECOND_NANOS, false),
        (0, 0, i64::MIN, 0, true),
        (0, 0, i64::MIN, -1, false),
        (0, 0, i64::MIN, i64::MAX, true),
        (i64::MAX, 0, 0, 0, false),
        (0, i64::MIN, 0, 0, false),
        // Terms of both signs count together.
        (1, 0, i64::MAX - MONTH_SECONDS, 0, true),
        (1, 0, i64::MAX - MONTH_SECONDS + 1, 0, false),
        (-1, 0, i64::MAX, 0, true),
    ] {
        let got = IsoDuration::new(m, d, s, n);
        assert_eq!(got.is_some(), inside, "{m} {d} {s} {n}");
        if let Some(x) = got {
            let nanos = i128::from(x.seconds()) * 1_000_000_000 + i128::from(x.nanos());
            assert_eq!((x.months(), x.days()), (m, d));
            assert_eq!(nanos, i128::from(s) * 1_000_000_000 + i128::from(n));
            assert_eq!(IsoDuration::parse(&x.text()), got, "{}", x.text());
        }
    }
}

/// A factor that is not finite, and a component that leaves `i64`, give no
/// duration: Neo4j returns zero for NaN (user decision of 2026-12-22).
#[test]
fn a_component_that_is_no_integer_gives_no_duration() {
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e19, -1e19] {
        for i in 0..4 {
            let mut parts = [0.0; 4];
            parts[i] = x;
            assert_eq!(IsoDuration::from_floats(parts), None, "{parts:?}");
        }
    }
}

/// The records of format version 3 and the two forms of version 2, byte by
/// byte: what each decodes to, and that the old ones are read alone.
#[test]
fn the_record_forms_of_a_duration() {
    // Header: tag << 3 | class. Integers are zigzag LEB128 varints.
    let cases: [(&[u8], Value, bool); 6] = [
        (&[0x89, 2, 3, 8, 5], dur(1, -2, 4, 5), true),
        (&[0x89, 0, 0, 0, 0], dur(0, 0, 0, 0), true),
        (&[0x80, 28], dur(14, 0, 0, 0), false),
        (&[0x80, 27], dur(-14, 0, 0, 0), false),
        // A day of version 2 is 86 400 seconds, and stays so.
        (&[0x88, 0x80, 0xc6, 0x0a, 0], dur(0, 0, 86_400, 0), false),
        (
            &[0x88, 1, 0x80, 0xca, 0xb5, 0xee, 1],
            dur(0, 0, -1, 500_000_000),
            false,
        ),
    ];
    for (bytes, v, written) in &cases {
        let whole = Some((v.clone(), bytes.len()));
        assert_eq!(record::decode_value(bytes), whole, "{bytes:x?}");
        let (built, n) = record::value_built(bytes).unwrap();
        assert_eq!((built.bytes, n), (32, bytes.len()), "{bytes:x?}");
        let encode = || {
            let mut out = Vec::new();
            record::encode_value(v, &mut out).unwrap();
            out
        };
        assert_eq!(encode() == *bytes, *written, "{v:?}");
        if !written {
            assert_eq!(record::with_format_2(encode), *bytes, "{v:?}");
        }
    }
    // Truncated, nanoseconds of a second, and unknown classes.
    for bytes in [
        &[0x89, 2, 3, 8][..],
        &[0x89, 0, 0, 0, 0x80, 0x94, 0xeb, 0xdc, 3],
        &[0x8a, 0, 0, 0, 0],
        &[0x81, 2],
    ] {
        assert_eq!(record::decode_value(bytes), None, "{bytes:x?}");
    }
}

/// `sum` of the order parts: durations of one average length are different
/// values in a fixed order.
#[test]
fn durations_of_one_length_differ_and_are_ordered() {
    let same = [
        dur(0, 0, 2_629_746, 0),
        dur(0, 30, 37_746, 0),
        dur(1, 0, 0, 0),
    ];
    for (i, a) in same.iter().enumerate() {
        for (j, b) in same.iter().enumerate() {
            assert_eq!(total_cmp(a, b), i.cmp(&j), "{a:?} {b:?}");
            assert_eq!(a == b, i == j);
        }
    }
}

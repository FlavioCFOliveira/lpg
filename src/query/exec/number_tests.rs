//! Tests of numbers and conversions in statements (rmp #555, #560 to #562,
//! #564, #565, #567). The expected values come from the rule of the task, or
//! were computed with 60-digit decimal arithmetic (Python's `decimal`).

use rand::RngExt;

use super::feature_tests::{check, check_with, outcome};
use super::spill_ops_tests::support_spill::MEMORY;
use super::tests::support::{rows, rows_in, session};
use super::{Params, collect, run};
use crate::query::expr::ArithOp;
use crate::test_support::r#gen::values::{number, random_value};
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::lexical::{TypeName, bit_eq, lexical};
use crate::types::temporal::Zone;
use crate::types::{Value, total_cmp};

/// rmp #567: every source group to every type. A pair that a line does not
/// name has no conversion: 22G03, and 22G0V between references.
#[test]
fn casts_of_every_pair_of_types() {
    const TYPES: [&str; 20] = [
        "BOOL",
        "STRING",
        "BYTES",
        "INT",
        "DECIMAL(5, 1)",
        "FLOAT",
        "DATE",
        "LOCAL TIME",
        "ZONED TIME",
        "LOCAL DATETIME",
        "ZONED DATETIME",
        "DURATION(YEAR TO MONTH)",
        "DURATION(DAY TO SECOND)",
        "LIST<STRING>",
        "RECORD {a STRING}",
        "PATH",
        "NODE",
        "EDGE",
        "ANY GRAPH",
        "TABLE {a INT}",
    ];
    let from: &[(&str, &[(&str, &str)])] = &[
        ("TRUE", &[("BOOL", "TRUE"), ("STRING", "'TRUE'")]),
        (
            "12",
            &[
                ("STRING", "'12'"),
                ("INT", "12"),
                ("DECIMAL(5, 1)", "12.0"),
                ("FLOAT", "12.0"),
            ],
        ),
        (
            "2.55",
            &[
                ("STRING", "'2.55'"),
                ("INT", "2"),
                ("DECIMAL(5, 1)", "2.6"),
                ("FLOAT", "2.55"),
            ],
        ),
        (
            "-1.9E0",
            &[
                ("STRING", "'-1.9'"),
                ("INT", "-1"),
                ("DECIMAL(5, 1)", "-1.9"),
                ("FLOAT", "-1.9"),
            ],
        ),
        (
            "' 1.5e1 '",
            &[
                ("BOOL", "22018"),
                ("STRING", "' 1.5e1 '"),
                ("INT", "15"),
                ("DECIMAL(5, 1)", "15.0"),
                ("FLOAT", "15.0"),
                ("DATE", "22007"),
                ("LOCAL TIME", "22007"),
                ("ZONED TIME", "22007"),
                ("LOCAL DATETIME", "22007"),
                ("ZONED DATETIME", "22007"),
                ("DURATION(YEAR TO MONTH)", "22G0H"),
                ("DURATION(DAY TO SECOND)", "22G0H"),
            ],
        ),
        (
            "'false'",
            &[
                ("BOOL", "FALSE"),
                ("STRING", "'false'"),
                ("INT", "22018"),
                ("DECIMAL(5, 1)", "22018"),
                ("FLOAT", "22018"),
                ("DATE", "22007"),
                ("LOCAL TIME", "22007"),
                ("ZONED TIME", "22007"),
                ("LOCAL DATETIME", "22007"),
                ("ZONED DATETIME", "22007"),
                ("DURATION(YEAR TO MONTH)", "22G0H"),
                ("DURATION(DAY TO SECOND)", "22G0H"),
            ],
        ),
        ("X'0AFF'", &[("BYTES", "X'0AFF'")]),
        (
            "DATE '2024-01-31'",
            &[
                ("STRING", "'2024-01-31'"),
                ("DATE", "2024-01-31"),
                ("LOCAL DATETIME", "2024-01-31T00:00:00"),
                ("ZONED DATETIME", "2024-01-31T00:00:00+00:00"),
            ],
        ),
        (
            "TIME '10:30:00'",
            &[
                ("STRING", "'10:30:00'"),
                ("LOCAL TIME", "10:30:00"),
                ("ZONED TIME", "10:30:00+00:00"),
            ],
        ),
        (
            "ZONED_TIME('10:30:00+02:00')",
            &[
                ("STRING", "'10:30:00+02:00'"),
                ("LOCAL TIME", "10:30:00"),
                ("ZONED TIME", "10:30:00+02:00"),
            ],
        ),
        (
            "TIMESTAMP '2024-01-31T10:30:00'",
            &[
                ("STRING", "'2024-01-31T10:30:00'"),
                ("DATE", "2024-01-31"),
                ("LOCAL TIME", "10:30:00"),
                ("ZONED TIME", "10:30:00+00:00"),
                ("LOCAL DATETIME", "2024-01-31T10:30:00"),
                ("ZONED DATETIME", "2024-01-31T10:30:00+00:00"),
            ],
        ),
        (
            "ZONED_DATETIME('2024-01-31T10:30:00+02:00')",
            &[
                ("STRING", "'2024-01-31T10:30:00+02:00'"),
                ("DATE", "2024-01-31"),
                ("LOCAL TIME", "10:30:00"),
                ("ZONED TIME", "10:30:00+02:00"),
                ("LOCAL DATETIME", "2024-01-31T10:30:00"),
                ("ZONED DATETIME", "2024-01-31T10:30:00+02:00"),
            ],
        ),
        (
            "DURATION 'P1Y2M'",
            &[("STRING", "'P1Y2M'"), ("DURATION(YEAR TO MONTH)", "P1Y2M")],
        ),
        (
            "DURATION 'P1DT1S'",
            &[
                ("STRING", "'P1DT1S'"),
                ("DURATION(DAY TO SECOND)", "P1DT1S"),
            ],
        ),
        ("[1, NULL]", &[("LIST<STRING>", "['1', NULL]")]),
        ("{a: 1, b: 2}", &[("RECORD {a STRING}", "RECORD {a: '1'}")]),
        ("p", &[("PATH", "same")]),
        ("n", &[("NODE", "same")]),
        ("e", &[("EDGE", "same")]),
        ("GRAPH CURRENT_GRAPH", &[("ANY GRAPH", "same")]),
        ("TABLE { RETURN 1 AS a }", &[("TABLE {a INT}", "same")]),
    ];
    let (_d, e) = db();
    rows(&e, "INSERT (:A)-[:T]->(:B)");
    let mut wrong = Vec::new();
    for (source, known) in from {
        let reference = |t: &str| {
            ["n", "e", "GRAPH", "TABLE", "NODE", "EDGE", "ANY G"]
                .iter()
                .any(|r| t.starts_with(r))
        };
        for t in TYPES {
            let want = known.iter().find(|(k, _)| *k == t).map(|(_, w)| *w);
            let fallback = if reference(source) && reference(t) {
                "22G0V"
            } else {
                "22G03"
            };
            let of = |x: &str| format!("MATCH p = (n)-[e]->() LET v = {source} RETURN {x} AS x");
            let run = |text: &str| outcome(&e, text, &Params::new(), MEMORY, false);
            let want = match want {
                Some("same") => run(&of("v")),
                w => w.unwrap_or(fallback).to_string(),
            };
            // The value of a row, and a constant that the binder folds.
            for text in [
                of(&format!("CAST(v AS {t})")),
                of(&format!("CAST(({source}) AS {t})")),
            ] {
                let got = run(&text);
                if got != want {
                    wrong.push(format!("{text}: {got}, not {want}"));
                }
            }
            let null = run(&of(&format!("CAST(NULL AS {t})")));
            assert_eq!(null, "NULL", "{t}");
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// rmp #567, #560, #561: ranges, lengths, elements, fields and unions.
#[test]
fn casts_to_narrower_types() {
    let (_d, e) = db();
    let cases: &[(&str, &str)] = &[
        ("CAST('12' AS INT)", "12"),
        ("CAST('x' AS INT)", "22018"),
        ("CAST('' AS INT)", "22018"),
        ("CAST('1e' AS INT)", "22018"),
        ("CAST(300 AS INT8)", "22003"),
        ("CAST(-128 AS INT8)", "-128"),
        ("CAST('1E999' AS FLOAT)", "22003"),
        ("CAST('Infinity' AS FLOAT)", "Infinity"),
        ("CAST('NaN' AS FLOAT)", "NaN"),
        ("CAST(CAST('NaN' AS FLOAT) AS INT)", "22003"),
        ("CAST(CAST('Infinity' AS FLOAT) AS DECIMAL)", "22003"),
        ("CAST(1E300 AS INT)", "22003"),
        ("CAST(1E300 AS FLOAT32)", "22003"),
        ("CAST(0.1E0 AS FLOAT32) = 0.1E0", "FALSE"),
        ("CAST(65504 AS FLOAT16)", "65504.0"),
        ("CAST(65520 AS FLOAT16)", "22003"),
        // Halfway points, away from zero.
        ("CAST(2.5 AS DECIMAL(3, 0))", "3"),
        ("CAST(-2.5 AS DECIMAL(3, 0))", "-3"),
        ("CAST(0.15 AS DECIMAL(3, 1))", "0.2"),
        ("CAST(999.95 AS DECIMAL(4, 1))", "22003"),
        ("CAST(99.94 AS DECIMAL(3, 1))", "99.9"),
        ("CAST(2.99 AS INT)", "2"),
        ("CAST(-2.99 AS INT)", "-2"),
        ("CAST(NULL AS INT NOT NULL)", "22004"),
        ("CAST('abc  ' AS STRING(3))", "'abc'"),
        ("CAST('abcd' AS STRING(3))", "22001"),
        ("CAST('ab' AS CHAR(4))", "'ab  '"),
        ("CAST('é𝄞' AS STRING(2))", "'é𝄞'"),
        ("CAST(X'0A0000' AS BYTES(1))", "X'0A'"),
        ("CAST(X'0A0100' AS BYTES(1))", "22001"),
        ("CAST(X'0A' AS BINARY(3))", "X'0A0000'"),
        ("CAST(123 AS STRING(2))", "22001"),
        ("CAST([1, 2, 3] AS LIST<INT>[2])", "22G0B"),
        ("CAST([1, 'x'] AS LIST<INT>)", "22G0C"),
        ("CAST([[1], ['2']] AS LIST<LIST<INT>>)", "[[1], [2]]"),
        ("CAST({a: 'x'} AS RECORD {a INT})", "22G0X"),
        ("CAST({b: 1} AS RECORD {a INT})", "22G0Y"),
        ("CAST({a: '1', b: 2} AS RECORD {b INT, a INT}).a", "1"),
        ("CAST('12' AS INT | STRING)", "'12'"),
        ("CAST('12' AS INT | BOOL)", "12"),
        ("CAST('true' AS INT | BOOL)", "TRUE"),
        ("CAST('abc' AS INT | BOOL)", "22G03"),
        (
            "CAST('2024-01-31T10:30:00[Europe/Lisbon]' AS ZONED DATETIME)",
            "2024-01-31T10:30:00+00:00[Europe/Lisbon]",
        ),
        ("CAST('P1Y' AS DURATION(DAY TO SECOND))", "22G0H"),
        ("CAST('2024-02-30' AS DATE)", "22007"),
        // The digits, not the bits, of a precision.
        ("127 IS TYPED INT8", "TRUE"),
        ("128 IS TYPED INT8", "FALSE"),
        ("(-128) IS TYPED INT8", "TRUE"),
        ("200 IS TYPED UINT8", "TRUE"),
        ("1.5F IS TYPED FLOAT32", "TRUE"),
        ("1.5E3D IS TYPED FLOAT64", "TRUE"),
        ("0.1E0 IS TYPED FLOAT32", "FALSE"),
        ("(-1) IS TYPED UINT8", "FALSE"),
        ("9223372036854775808 IS TYPED UINT64", "TRUE"),
        ("9223372036854775808 IS TYPED INT64", "FALSE"),
        ("99 IS TYPED INT(2)", "TRUE"),
        ("CAST(1 AS INT(77))", "42001"),
        ("CAST(1 AS UINT(78))", "42001"),
        ("CAST(1 AS DECIMAL(39))", "42001"),
        ("CAST(1 AS DECIMAL(2, 3))", "42001"),
    ];
    let texts: Vec<(String, &str)> = cases
        .iter()
        .map(|(x, w)| (format!("RETURN {x} AS x"), *w))
        .collect();
    let texts: Vec<(&str, &str)> = texts.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&e, &texts);
}

/// rmp #560: each integer type holds its ends and no more.
#[test]
fn integer_types_end_where_their_bits_do() {
    use num_bigint::BigInt;
    let (_d, e) = db();
    let is = |n: &BigInt, t: &str| {
        let text = format!("RETURN CAST('{n}' AS {t}) IS TYPED {t} AS x");
        outcome(&e, &text, &Params::new(), MEMORY, false)
    };
    let types = [
        (8, "INT8", "UINT8"),
        (16, "INT16", "UINT16"),
        (16, "SMALLINT", "USMALLINT"),
        (32, "INT32", "UINT32"),
        (64, "INT64", "UINT64"),
        (64, "INT", "UINT"),
        (64, "BIGINT", "UBIGINT"),
        (128, "INT128", "UINT128"),
        (256, "INT256", "UINT256"),
        (32, "INTEGER32", "UNSIGNED INTEGER32"),
        (128, "SIGNED INTEGER128", "UNSIGNED INTEGER128"),
    ];
    for (bits, signed, unsigned) in types {
        let half = BigInt::from(1) << (bits - 1);
        for (t, low, high) in [
            (signed, -&half, &half - 1),
            (unsigned, BigInt::ZERO, (&half << 1) - 1),
        ] {
            for n in [&low, &high] {
                assert_eq!(is(n, t), "TRUE", "{n} in {t}");
            }
            for n in [low - 1, high + 1] {
                assert_eq!(is(&n, t), "22003", "{n} in {t}");
            }
        }
    }
}

lpg_test! {
    /// rmp #567: a value of any type, cast to a string and back, is the same.
    fn a_value_survives_its_string(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("values");
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..3_000 {
            let v = if i % 2 == 0 { number(&mut rng) } else { random_value(&mut rng, 2) };
            let t = match TypeName::of(&v) {
                TypeName::Integer => "INT256 | UINT256",
                TypeName::Float => "FLOAT",
                TypeName::Float128 => "FLOAT128",
                TypeName::Float256 => "FLOAT256",
                TypeName::Decimal => "DECIMAL",
                _ => match &v {
                    Value::Bool(_) => "BOOL",
                    Value::String(_) => "STRING",
                    Value::Date(_) => "DATE",
                    Value::LocalTime(_) => "LOCAL TIME",
                    Value::ZonedTime(_) => "ZONED TIME",
                    Value::LocalDateTime(_) => "LOCAL DATETIME",
                    Value::ZonedDateTime(_) => "ZONED DATETIME",
                    _ => continue,
                },
            };
            // `DECIMAL` alone has the scale 0 (IL011): the scale is named.
            let t = match &v {
                Value::Numeric(n) if t == "DECIMAL" => {
                    format!("DECIMAL(38, {})", n.as_decimal().unwrap().scale())
                }
                _ => t.to_string(),
            };
            seen.insert(t.split('(').next().unwrap().to_string());
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let params = Params::from([("v".to_string(), v.clone())]);
            let text = format!("RETURN CAST(CAST($v AS STRING) AS {t}) AS x");
            let got = rows_in(&mut tx, &text, &params).unwrap_or_else(|err| panic!("{} {t}: {err}", lexical(&v)));
            assert!(bit_eq(&got[0][0], &v), "{} came back as {}", lexical(&v), lexical(&got[0][0]));
        }
        assert_eq!(seen.len(), 12, "{seen:?}");
    }
}

/// rmp #567: 01004 for each cast that cuts padding, also in a list, and for
/// no other statement.
#[test]
fn a_cast_that_cuts_spaces_warns() {
    let (_d, e) = db();
    for (x, warned) in [
        ("CAST('abc  ' AS STRING(3))", true),
        ("CAST($s AS STRING(3))", true),
        ("CAST(['a', 'abc  '] AS LIST<STRING(3)>)", true),
        ("CAST({a: 'abc  '} AS RECORD {a STRING(3)}).a", true),
        ("CAST(X'0A00' AS BYTES(1))", true),
        ("CAST('abc' AS STRING(3))", false),
        ("CAST('ab' AS CHAR(3))", false),
        ("CASE WHEN FALSE THEN CAST('abc  ' AS STRING(3)) END", false),
    ] {
        let params = Params::from([("s".to_string(), Value::string("abc  "))]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for text in [
            format!("RETURN {x} AS x"),
            format!("FOR i IN [1, 2] RETURN {x} AS x"),
        ] {
            let mut c = run(&text, &mut tx, &session(), &params).unwrap();
            collect(&mut c, &mut tx).unwrap();
            let codes: Vec<&str> = c.warnings().iter().map(|w| w.code()).collect();
            assert_eq!(codes, if warned { vec!["01004"] } else { vec![] }, "{text}");
        }
    }
}

/// rmp #567, #551: a cast reads the zone of the session that runs it, also
/// from a plan that another session made. The zones have daylight saving
/// time: New York skips 02:30 on 2024-03-10 and has 01:30 twice on
/// 2024-11-03.
#[test]
fn a_cast_takes_the_zone_of_its_session() {
    let (_d, e) = db();
    for (zone, text, want) in [
        (
            "America/New_York",
            "CAST('2024-01-31T10:30:00' AS ZONED DATETIME)",
            "2024-01-31T10:30:00-05:00[America/New_York]",
        ),
        (
            "Europe/Lisbon",
            "CAST('2024-07-31T10:30:00' AS ZONED DATETIME)",
            "2024-07-31T10:30:00+01:00[Europe/Lisbon]",
        ),
        (
            "America/New_York",
            "CAST('2024-07-31T10:30:00' AS ZONED DATETIME)",
            "2024-07-31T10:30:00-04:00[America/New_York]",
        ),
        (
            "+05:30",
            "CAST('2024-07-31T10:30:00' AS ZONED DATETIME)",
            "2024-07-31T10:30:00+05:30",
        ),
        (
            "America/New_York",
            "CAST('2024-03-10T02:30:00' AS ZONED DATETIME)",
            "2024-03-10T03:30:00-04:00[America/New_York]",
        ),
        (
            "America/New_York",
            "CAST('2024-11-03T01:30:00' AS ZONED DATETIME)",
            "2024-11-03T01:30:00-04:00[America/New_York]",
        ),
        ("+05:30", "CAST('10:30:00' AS ZONED TIME)", "10:30:00+05:30"),
        ("-03:00", "CAST('10:30:00' AS ZONED TIME)", "10:30:00-03:00"),
        (
            "-03:00",
            "CAST(DATE '2024-01-31' AS ZONED DATETIME)",
            "2024-01-31T00:00:00-03:00",
        ),
        (
            "-03:00",
            "CAST('10:30:00+01:00' AS ZONED TIME)",
            "10:30:00+01:00",
        ),
    ] {
        let mut s = session();
        s.zone = Zone::parse(zone).unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(&format!("RETURN {text} AS x"), &mut tx, &s, &Params::new()).unwrap();
        let got = collect(&mut c, &mut tx).unwrap();
        assert_eq!(lexical(&got[0][0]), want, "{zone}: {text}");
    }
}

/// rmp #567: a padded result is charged before it is built.
#[test]
fn a_huge_padded_string_stays_under_the_cap() {
    let (_d, e) = crate::tx::tests::db_with_cap(16 << 20);
    let info = allocation_counter::measure(|| {
        for x in [
            "CAST($s AS CHAR(4000000000))",
            "CAST($b AS BINARY(4000000000))",
        ] {
            let params = Params::from([
                ("s".to_string(), Value::string("a")),
                ("b".to_string(), Value::Bytes(vec![1].into())),
            ]);
            let got = outcome(&e, &format!("RETURN {x} AS x"), &params, MEMORY, false);
            assert!(
                got.starts_with("51N") || got.starts_with("53"),
                "{x}: {got}"
            );
        }
    });
    assert!(info.bytes_max < 32 << 20, "{info:?}");
}

/// rmp #561, #564, #565: arithmetic and comparison in statements.
#[test]
fn arithmetic_of_exact_and_approximate_numbers() {
    let (_d, e) = db();
    let cases: &[(&str, &str)] = &[
        ("0.1 + 0.2 = 0.3", "TRUE"),
        ("0.1E0 + 0.2E0 = 0.3E0", "FALSE"),
        ("1.0 = 1", "TRUE"),
        ("1.50M", "1.50"),
        ("15M", "15"),
        ("1.5E1M", "15"),
        ("1.5 * 1.5", "2.25"),
        ("1.0 / 3", "0.3333333"),
        ("2.0 / 3", "0.6666667"),
        ("-2.0 / 3", "-0.6666667"),
        ("1 / 3", "0"),
        ("1.0 / 0", "22012"),
        ("1 / 0", "22012"),
        // A literal of 39 digits.
        ("99999999999999999999999999999999999999.0 * 10", "22003"),
        ("99999999999999999999999999999999999999M * 10", "22003"),
        ("99999999999999999999999999999999999999M + 1", "22003"),
        ("9223372036854775807 + 1", "22003"),
        ("9223372036854775808 + 1", "9223372036854775809"),
        ("9223372036854775808 - 1", "9223372036854775807"),
        ("-9223372036854775808", "-9223372036854775808"),
        (
            "115792089237316195423570985008687907853269984665640564039457584007913129639935 + 1",
            "22003",
        ),
        (
            "115792089237316195423570985008687907853269984665640564039457584007913129639936",
            "22003",
        ),
        ("1E0 / 0E0", "Infinity"),
        ("-1E0 / 0E0", "-Infinity"),
        ("1E308 * 10E0", "Infinity"),
        ("0E0 / 0E0 = 0E0 / 0E0", "FALSE"),
        ("0E0 / 0E0 < 1", "FALSE"),
        ("0E0 / 0E0 > 1", "FALSE"),
        ("0E0 / 0E0 <> 1", "TRUE"),
        ("-0E0 = 0", "TRUE"),
        ("1 / 0E0", "Infinity"),
        ("1.5 / 0E0", "Infinity"),
        ("1E999", "22003"),
        ("9007199254740993 = 9007199254740992E0", "FALSE"),
        ("9007199254740993 > 9007199254740992E0", "TRUE"),
        ("0.1 = 0.1E0", "FALSE"),
        ("0.5 = 0.5E0", "TRUE"),
        // A number has no declared width: 1 is a FLOAT64 whatever its cast.
        ("CAST(1 AS FLOAT128) / 3 = CAST(1 AS FLOAT) / 3", "TRUE"),
    ];
    let texts: Vec<(String, &str)> = cases
        .iter()
        .map(|(x, w)| (format!("RETURN {x} AS x"), *w))
        .collect();
    let texts: Vec<(&str, &str)> = texts.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&e, &texts);
    check(
        &e,
        &[
            // Totals that change their type on the way, spilled too.
            (
                "FOR x IN [0.1, 0.2, 0.3, NULL] RETURN SUM(x) AS s, AVG(x) AS a",
                "0.6, 0.2000000",
            ),
            ("FOR x IN [1, 0.25, 2] RETURN SUM(x) AS s", "3.25"),
            (
                "FOR x IN [1, 0.5, 0.5E0] RETURN SUM(x) AS s, AVG(x) AS a",
                "2.0, 0.6666666666666666",
            ),
            ("FOR x IN [1E308, 1E308] RETURN SUM(x) AS s", "Infinity"),
            (
                "FOR x IN [1E0 / 0E0, -1E0 / 0E0] RETURN SUM(x) AS s, AVG(x) AS a",
                "NaN, NaN",
            ),
            (
                "FOR x IN [9223372036854775808, 9223372036854775808] RETURN SUM(x) AS s",
                "18446744073709551616",
            ),
            (
                "FOR x IN [9223372036854775808, 0.5, 3, 1E0] RETURN MAX(x) AS a, MIN(x) AS b",
                "9223372036854775808, 0.5",
            ),
            (
                "FOR x IN [2, 0.5, 1E0 / 0E0, 0E0 / 0E0, 9223372036854775808, 1.5E0, -1] RETURN x ORDER BY x",
                "> -1; 0.5; 1.5; 2; 9223372036854775808; Infinity; NaN",
            ),
            (
                "FOR x IN [0E0 / 0E0, 0E0 / 0E0, -0E0, 0, 0.0] RETURN DISTINCT x = x AS x, COUNT(*) AS k GROUP BY x",
                "FALSE, 2; TRUE, 3",
            ),
        ],
    );
}

lpg_test! {
    /// rmp #565: a constant expression, its parameters, and the arithmetic
    /// of the processor on FLOAT64 agree bit for bit.
    fn constants_and_parameters_give_the_same_floats(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("floats");
        let ops = [("+", ArithOp::Add), ("-", ArithOp::Sub), ("*", ArithOp::Mul), ("/", ArithOp::Div)];
        for _ in 0..1_500 {
            let mut pick = || loop {
                if let v @ Value::Float(_) = number(&mut rng) {
                    return v;
                }
            };
            let (a, b) = (pick(), pick());
            let (Value::Float(x), Value::Float(y)) = (&a, &b) else { unreachable!() };
            let (op, kind) = ops[rng.random_range(0..4)];
            let want = match kind {
                ArithOp::Add => x + y,
                ArithOp::Sub => x - y,
                ArithOp::Mul => x * y,
                ArithOp::Div => x / y,
            };
            let text = format!(
                "RETURN CAST('{}' AS FLOAT) {op} CAST('{}' AS FLOAT) AS c, $a {op} $b AS p",
                lexical(&a), lexical(&b)
            );
            let params = Params::from([("a".to_string(), a.clone()), ("b".to_string(), b.clone())]);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let got = rows_in(&mut tx, &text, &params).unwrap();
            for g in &got[0] {
                let Value::Float(g) = g else { panic!("{text}: {g:?}") };
                assert!(g.to_bits() == want.to_bits() || g.is_nan() && want.is_nan(), "{text}: {g}, not {want}");
            }
        }
    }
}

lpg_test! {
    /// rmp #560 and #561: `ORDER BY` and an index range over properties of
    /// every numeric type agree with the exact order.
    fn an_index_holds_numbers_in_exact_order(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("numbers");
        let mut all: Vec<Value> = (0..300).map(|_| number(&mut rng)).collect();
        let list = Value::List(all.clone().into());
        let params = Params::from([("l".to_string(), list)]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(&mut tx, "FOR x IN $l INSERT (:N {x: x})", &params).unwrap();
        tx.commit().unwrap();
        all.sort_by(total_cmp);
        let key = |v: &Value| {
            let mut k = Vec::new();
            crate::types::key::encode(v, &mut k);
            k
        };
        let keys = |vs: &mut dyn Iterator<Item = &Value>| vs.map(key).collect::<Vec<_>>();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let got = rows_in(&mut tx, "MATCH (n:N) RETURN n.x AS x ORDER BY x", &Params::new()).unwrap();
        assert_eq!(keys(&mut got.iter().map(|r| &r[0])), keys(&mut all.iter()));
        for _ in 0..40 {
            let from = number(&mut rng);
            let nan = matches!(from, Value::Float(f) if f.is_nan());
            let params = Params::from([("f".to_string(), from.clone())]);
            let got = rows_in(&mut tx, "MATCH (n:N) WHERE n.x >= $f RETURN n.x AS x ORDER BY x", &params).unwrap();
            let is_nan = |v: &Value| matches!(v, Value::Float(f) if f.is_nan());
            let want = keys(&mut all.iter().filter(|v| !nan && !is_nan(v) && total_cmp(v, &from).is_ge()));
            assert_eq!(keys(&mut got.iter().map(|r| &r[0])), want, "from {}", lexical(&from));
            let got = rows_in(&mut tx, "MATCH (n:N {x: $f}) RETURN n.x AS x", &params).unwrap();
            let want = all.iter().filter(|v| !nan && total_cmp(v, &from).is_eq()).count();
            assert_eq!(got.len(), want, "equal to {}", lexical(&from));
        }
    }
}

/// rmp #562: each numeric function: values computed with 60 digits, within
/// one unit in the last place; the ends of its domain; null and other types.
#[test]
fn numeric_functions() {
    let (_d, e) = db();
    #[allow(clippy::approx_constant)]
    let near: &[(&str, f64)] = &[
        ("SIN(0.5)", 0.479425538604203),
        ("SIN(-2)", -0.9092974268256817),
        ("SIN(10)", -0.5440211108893698),
        ("COS(0.5)", 0.8775825618903728),
        ("COS(-2)", -0.4161468365471424),
        ("COS(10)", -0.8390715290764524),
        ("TAN(0.5)", 0.5463024898437905),
        ("TAN(-2)", 2.185039863261519),
        ("COT(0.5)", 1.830487721712452),
        ("COT(-2)", 0.45765755436028577),
        ("SINH(0.5)", 0.5210953054937474),
        ("SINH(-2)", -3.6268604078470186),
        ("COSH(0.5)", 1.1276259652063807),
        ("COSH(-2)", 3.7621956910836314),
        ("TANH(0.5)", 0.46211715726000974),
        ("TANH(-2)", -0.9640275800758169),
        ("ASIN(0.5)", 0.5235987755982989),
        ("ASIN(-1)", -1.5707963267948966),
        ("ACOS(0.5)", 1.0471975511965979),
        ("ACOS(-1)", 3.141592653589793),
        ("ATAN(0.5)", 0.4636476090008061),
        ("ATAN(-2)", -1.1071487177940904),
        ("DEGREES(0.5)", 28.64788975654116),
        ("DEGREES(-2)", -114.59155902616465),
        ("RADIANS(90)", 1.5707963267948966),
        ("RADIANS(-2)", -0.03490658503988659),
        ("EXP(0.5)", 1.6487212707001282),
        ("EXP(-2)", 0.1353352832366127),
        ("LN(0.5)", -0.6931471805599453),
        ("LN(10)", 2.302585092994046),
        ("LOG10(0.5)", -0.3010299956639812),
        ("LOG(10, 2)", 0.3010299956639812),
        ("POWER(1.5, 2.5)", 2.7556759606310752),
    ];
    for (x, want) in near {
        let got = rows(&e, &format!("RETURN {x} AS x"));
        let Value::Float(got) = got[0][0] else {
            panic!("{x}: {got:?}")
        };
        let ulp = f64::from_bits(want.abs().to_bits() + 1) - want.abs();
        assert!((got - want).abs() <= ulp, "{x}: {got}, not {want}");
    }
    let cases: &[(&str, &str)] = &[
        ("SQRT(2)", "1.4142135623730951"),
        ("SQRT(0.25)", "0.5"),
        ("LOG10(1000)", "3.0"),
        ("LOG(2, 8E0)", "3.0"),
        ("DEGREES(RADIANS(180))", "180.0"),
        ("POWER(2, 10)", "1024.0"),
        ("POWER(2, -1)", "0.5"),
        ("POWER(0, 0)", "1.0"),
        ("EXP(0)", "1.0"),
        // The type of the argument stays.
        ("ABS(-3)", "3"),
        ("ABS(-3.50)", "3.50"),
        ("ABS(-3E0)", "3.0"),
        ("ABS(-9223372036854775808)", "22003"),
        ("MOD(-7, 3)", "-1"),
        ("MOD(7, -3)", "1"),
        ("MOD(7.5, 2)", "1.5"),
        ("MOD(-7.5E0, 2)", "-1.5"),
        ("CEIL(1.2)", "2"),
        ("CEILING(-1.2)", "-1"),
        ("FLOOR(-1.2)", "-2"),
        ("FLOOR(-1.2E0)", "-2.0"),
        ("FLOOR(7)", "7"),
        ("CEIL(7)", "7"),
        // The ends of the domains.
        ("MOD(1, 0)", "22012"),
        ("MOD(1.5, 0)", "22012"),
        ("LN(0)", "2201E"),
        ("LN(-1)", "2201E"),
        ("LOG10(0)", "2201E"),
        ("LOG(1, 5)", "2201E"),
        ("LOG(0, 5)", "2201E"),
        ("LOG(2, 0)", "2201E"),
        ("POWER(0, -1)", "2201F"),
        ("POWER(-1, 0.5)", "2201F"),
        ("SQRT(-1)", "2201F"),
        ("EXP(1000)", "Infinity"),
        ("COT(0)", "Infinity"),
    ];
    let mut texts: Vec<(String, String)> = cases
        .iter()
        .map(|(x, w)| (format!("RETURN {x} AS x"), w.to_string()))
        .collect();
    for f in [
        "ABS", "CEIL", "FLOOR", "SQRT", "EXP", "LN", "LOG10", "SIN", "COS", "TAN", "COT", "SINH",
        "COSH", "TANH", "ASIN", "ACOS", "ATAN", "DEGREES", "RADIANS",
    ] {
        texts.push((format!("RETURN {f}(NULL) AS x"), "NULL".into()));
        texts.push((format!("RETURN {f}($s) AS x"), "22G03".into()));
    }
    for f in ["MOD", "POWER", "LOG"] {
        texts.push((
            format!("RETURN {f}(NULL, 2) AS a, {f}(2, NULL) AS b"),
            "NULL, NULL".into(),
        ));
        texts.push((format!("RETURN {f}($s, 2) AS x"), "22G03".into()));
        texts.push((format!("RETURN {f}(2, $s) AS x"), "22G03".into()));
    }
    let texts: Vec<(&str, &str)> = texts
        .iter()
        .map(|(t, w)| (t.as_str(), w.as_str()))
        .collect();
    check_with(
        &e,
        &Params::from([("s".to_string(), Value::string("a"))]),
        &texts,
    );
}

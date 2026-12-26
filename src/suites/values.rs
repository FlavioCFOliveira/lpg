//! The value matrix (TS-30 Data boundaries; rmp #469): one set of values,
//! every edge case of every type with seeded ones, through every way into
//! the database and every way out, compared bit for bit.
//!
//! - **In:** a parameter of `INSERT` and of `SET`, a GQL literal, and both
//!   import modes of every format.
//! - **Out:** result rows, plain and through sorts, grouping and `DISTINCT`
//!   that spill; equality and range seeks of an index, against the same
//!   question without one; a full scan; the export in every format, read
//!   back; backup and restore; checkpoint and reopen; and a migration.
//!
//! The same is done for the names of labels, edge types, properties and
//! graphs. A value or a name that a way cannot carry must be refused: it
//! is never changed.
//!
//! The expected data are the generator's values, never what lpg returned.
//! The literals are written here, not with lpg's own writer.
//!
//! PostgreSQL proves its types the same way, by text and binary round trips
//! of the extremes of each (`src/test/regress/sql/float8.sql`,
//! `timestamptz.sql`, @ `9d8a5ab`), and SQLite with `test/fuzzdata*.db` read
//! back through every path of `test/fuzzcheck.c` (@ `27b37bc`). Studied
//! only.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{Offset, TimeZone};
use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use crate::ops::bulk::{ExportScope, Format, ImportMode, ImportRequest, ImportTarget, InputFile};
use crate::ops::migrate::migrate_with;
use crate::ops::migrate::tests::{TEST_FORMATS, downgrade_to_format_0};
use crate::storage::FsStorage;
use crate::storage::sort::MIN_MEMORY;
use crate::sync::Arc;
use crate::test_support::env::Suppress;
use crate::test_support::r#gen::names::{self, NameClass, name_of};
use crate::test_support::r#gen::values::{PROPERTY_KINDS, property_value, random_value, zoned};
use crate::test_support::model::{
    DEFAULT_GRAPH_PATH, DbState, GraphModel, ModelEdge, ModelGraph, ModelNode, graph_path,
};
use crate::test_support::{OWNER, TestContext, lpg_test};
use crate::types::decimal::Decimal;
use crate::types::lexical::bit_eq;
use crate::types::numeric::Num;
use crate::types::{IsoDuration, Point, Srid, Value, ZonedDateTime, ZonedTime};
use crate::{Database, Entity, Error, IndexKind, Parameters, Session};

const FORMATS: [Format; 4] = [
    Format::Dump,
    Format::Csv,
    Format::JsonLines,
    Format::GraphMl,
];
const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];

fn s(x: &str) -> Value {
    Value::string(x)
}

fn list(items: Vec<Value>) -> Value {
    Value::List(items.into())
}

fn offset_at(ts: Timestamp, seconds: i32) -> Value {
    let offset = Offset::from_seconds(seconds).expect("an offset");
    Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(ts, offset)))
}

/// The edge cases that a property can hold.
#[allow(clippy::too_many_lines)]
pub(super) fn edge_values() -> Vec<Value> {
    let mut v = vec![Value::Bool(true), Value::Bool(false)];
    let two53 = 1i64 << 53;
    v.extend(
        [
            0,
            1,
            -1,
            127,
            128,
            -128,
            -129,
            32_767,
            32_768,
            -32_769,
            65_535,
            i64::from(i32::MAX),
            i64::from(i32::MIN),
            i64::from(u32::MAX) + 1,
            two53 - 1,
            two53,
            two53 + 1,
            -two53 - 1,
            i64::MAX,
            i64::MAX - 1,
            i64::MIN,
            i64::MIN + 1,
        ]
        .map(Value::Int),
    );
    v.extend(
        [
            0.0,
            -0.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            5e-324,
            -5e-324,
            f64::from_bits(0x000F_FFFF_FFFF_FFFF),
            f64::MIN_POSITIVE,
            f64::MAX,
            f64::MIN,
            f64::EPSILON,
            0.1,
            0.1 + 0.2,
            1.0 / 3.0,
            1.0,
            -1.0,
            1e15,
            1e16,
            1e17,
            1e-4,
            1e-5,
            1e22,
            1e23,
            1.25e-7,
            9_007_199_254_740_993.0,
            9_223_372_036_854_775_808.0,
            -9_223_372_036_854_775_808.0,
            16_777_217.0,
            f64::from(f32::MAX),
            1.0e-45,
        ]
        .map(Value::Float),
    );
    for t in [
        "",
        " ",
        "  a  ",
        "\0",
        "a\0b",
        "\t",
        "\n",
        "\r",
        "\r\n",
        "a\r\nb\rc\nd",
        "\u{1}\u{2}\u{1f}",
        "\u{7f}",
        "\u{85}",
        "\u{a0}",
        "\u{2028}\u{2029}",
        "\u{feff}a",
        "\u{fffd}",
        "\u{fffe}",
        "\u{ffff}",
        "\u{10ffff}",
        "\u{e000}",
        "𝄞😀",
        "👩\u{200d}👩\u{200d}👧",
        "é",
        "e\u{301}",
        "ﬁ",
        "İı",
        "ß",
        "שלום",
        "\u{202e}abc",
        "'",
        "''",
        "\"",
        "\"\"",
        "`",
        "\\",
        "\\\\",
        "\\n",
        "\\u0041",
        "\\'",
        "a;b",
        ";",
        ",",
        "a,\"b\"\n",
        "[1, 2]",
        "['a']",
        "NULL",
        "null",
        "true",
        "TRUE",
        "1",
        "01",
        "1.0",
        "NaN",
        "Infinity",
        "2020-01-01",
        "P1D",
        "<a>",
        "</data>",
        "&",
        "&amp;",
        "&#0;",
        "]]>",
        "<!--",
        "{\"$lpg_type\":\"INTEGER\"}",
        "$value",
        "=1+1",
        "#",
        "--",
        "//",
        "/*",
    ] {
        v.push(s(t));
    }
    // Lengths around the inline limit of a leaf, a page and a frame.
    for n in [
        255, 256, 989, 1_024, 2_040, 2_047, 2_048, 2_049, 8_142, 8_192, 70_000,
    ] {
        v.push(s(&"x".repeat(n)));
        v.push(s(&"é𝄞\0".repeat(n / 7)));
    }
    for b in [
        &b""[..],
        b"\0",
        b"\0\0",
        b"\xff",
        b"\xc3\x28",
        b"'",
        b"\\",
        b"a",
    ] {
        v.push(Value::Bytes(Arc::from(b)));
    }
    v.push(Value::Bytes(Arc::from((0..=255).collect::<Vec<u8>>())));
    v.push(Value::Bytes(Arc::from(
        (0..20_000u32)
            .map(|i| (i * 7 % 251) as u8)
            .collect::<Vec<u8>>(),
    )));
    let dates = [
        Date::MIN,
        Date::MAX,
        Date::constant(0, 1, 1),
        Date::constant(-1, 12, 31),
        Date::constant(0, 2, 29),
        Date::constant(1582, 10, 10),
        Date::constant(1969, 12, 31),
        Date::constant(1970, 1, 1),
        Date::constant(2024, 2, 29),
        Date::constant(9999, 1, 1),
        Date::constant(999, 12, 31),
    ];
    v.extend(dates.map(Value::Date));
    let times = [
        Time::MIN,
        Time::MAX,
        Time::constant(0, 0, 0, 1),
        Time::constant(12, 0, 0, 0),
        Time::constant(23, 59, 59, 0),
        Time::constant(1, 2, 3, 100_000_000),
        Time::constant(1, 2, 3, 120),
        Time::constant(1, 2, 0, 0),
    ];
    v.extend(times.map(Value::LocalTime));
    for d in dates {
        for t in [times[0], times[1], times[2]] {
            v.push(Value::LocalDateTime(DateTime::from_parts(d, t)));
        }
    }
    for offset in [
        0, 1, -1, 59, 60, -60, 19_800, 20_700, -34_200, 50_400, 93_599, -93_599,
    ] {
        for time in [Time::MIN, Time::MAX, Time::constant(6, 30, 0, 5)] {
            v.push(Value::ZonedTime(ZonedTime { time, offset }));
        }
    }
    let at = |t: &str| -> Timestamp { t.parse().expect("an instant") };
    let instants = [
        Timestamp::UNIX_EPOCH,
        at("1969-12-31T23:59:59.999999999Z"),
        at("1969-12-31T23:59:58.000000001Z"),
        at("1970-01-01T00:00:00.000000001Z"),
        at("2026-10-25T00:30:00Z"),
        at("0000-01-01T00:00:00Z"),
        at("-000044-03-15T12:00:00Z"),
        at("9998-12-31T23:59:59.999999999Z"),
    ];
    for ts in instants {
        for o in [0, 3_600, -3_600, 19_800, 1_172, -1, 93_599, -93_599] {
            v.push(offset_at(ts, o));
        }
    }
    for ts in [Timestamp::MIN, Timestamp::MAX] {
        v.push(offset_at(ts, 0));
    }
    for z in [
        // Both instants of a repeated local time.
        "2026-10-25T01:30:00+01:00[Europe/Lisbon]",
        "2026-10-25T01:30:00+00:00[Europe/Lisbon]",
        // The two sides of a gap, and one of half an hour.
        "2026-03-29T00:59:59.999999999+00:00[Europe/Lisbon]",
        "2026-03-29T02:00:00+01:00[Europe/Lisbon]",
        "2026-04-05T01:45:00+11:00[Australia/Lord_Howe]",
        "2026-04-05T01:45:00+10:30[Australia/Lord_Howe]",
        // Offsets with seconds, before standard time.
        "1850-01-01T00:00:00-04:56:02[America/New_York]",
        "1850-01-01T00:00:00+00:17:30[Europe/Brussels]",
        "2026-01-01T00:00:00+05:30[Asia/Kolkata]",
        "2026-01-01T00:00:00+05:45[Asia/Kathmandu]",
        // Links, fixed zones and zones of offset zero.
        "2026-01-01T00:00:00+00:00[Africa/Dakar]",
        "2026-01-01T00:00:00-12:00[Etc/GMT+12]",
        "2026-01-01T00:00:00+14:00[Etc/GMT-14]",
        "2026-01-01T00:00:00+00:00[UTC]",
        "2026-01-01T00:00:00+00:00[Etc/UTC]",
        "2026-01-01T00:00:00+00:00[GMT]",
        "2026-01-01T00:00:00+00:00[Africa/Abidjan]",
        "2026-01-01T00:00:00-03:00[America/Argentina/Buenos_Aires]",
        // Far years, whose offsets come from the rule and not the table.
        "9000-07-01T00:00:00+02:00[Europe/Paris]",
        "-000500-07-01T00:00:00+00:00[UTC]",
    ] {
        v.push(zoned(z));
    }
    let most = i64::MAX / 2_629_746;
    for (m, d, sec, n) in [
        (0, 0, 0, 0),
        (0, 0, 0, 1),
        (0, 0, 0, -1),
        (0, 0, -1, 1),
        (0, 0, -1, 999_999_999),
        (1, 0, 0, 0),
        (-1, 0, 0, 0),
        (12, 0, 0, 0),
        (11, 0, 0, 0),
        (-13, 0, 0, 0),
        (0, 1, 0, 0),
        (0, 30, 0, 0),
        (0, -1, 0, 0),
        (0, 7, 0, 0),
        (0, 0, 86_400, 0),
        (0, 0, 60, 0),
        (0, 0, 3_600, 0),
        (1, -1, 1, -1),
        (-1, 1, -1, 1),
        (14, 3, 14_706, 500_000_000),
        (-14, -3, -14_706, -500_000_000),
        (0, 0, i64::MAX, 999_999_999),
        (0, 0, i64::MIN, 0),
        (most, 0, 0, 0),
        (-most, 0, 0, 0),
        (0, i64::MAX / 86_400, 0, 0),
        (0, i64::MIN / 86_400, 0, 0),
    ] {
        v.push(IsoDuration::new(m, d, sec, n).expect("a duration").into());
    }
    for (srid, c) in [
        (Srid::Cartesian2D, vec![0.0, -0.0]),
        (Srid::Cartesian2D, vec![f64::MAX, f64::MIN]),
        (Srid::Cartesian2D, vec![5e-324, 0.1]),
        (Srid::Cartesian3D, vec![-0.0, 1e300, -1e-300]),
        (Srid::Wgs84_2D, vec![180.0, 90.0]),
        (Srid::Wgs84_2D, vec![-180.0, -90.0]),
        (Srid::Wgs84_2D, vec![-0.0, -0.0]),
        (Srid::Wgs84_2D, vec![-9.139_336_9, 38.722_252_4]),
        (Srid::Wgs84_3D, vec![12.5, -45.0, -11_000.125]),
        (Srid::Wgs84_3D, vec![0.0, 0.0, f64::MAX]),
    ] {
        v.push(Value::Point(Box::new(
            Point::new(srid, &c).expect("a point"),
        )));
    }
    // Lists: each scalar alone (the long ones left out), pairs of equal and
    // of different types, and the empty list.
    let scalars: Vec<Value> = v
        .iter()
        .filter(|x| !matches!(x, Value::String(t) if t.len() > 300))
        .cloned()
        .collect();
    v.extend(scalars.iter().step_by(3).map(|x| list(vec![x.clone()])));
    v.push(list(vec![]));
    let texts = scalars.iter().filter(|x| matches!(x, Value::String(_)));
    v.push(list(texts.cloned().collect()));
    v.push(list(
        scalars
            .iter()
            .filter(|x| matches!(x, Value::Float(_)))
            .cloned()
            .collect(),
    ));
    v.push(list((0..3_000).map(Value::Int).collect()));
    // The ends of the wide types, and one number in several forms.
    for (n, scale) in [
        (10i128.pow(38) - 1, 38),
        (1 - 10i128.pow(38), 0),
        (0, 0),
        (0, 38),
        (100, 2),
        (15, 1),
    ] {
        v.push(Decimal::new(n, scale).expect("a decimal").into());
    }
    let two_255 = "57896044618658097711785492504343953926634992332820282019728792003956564819968";
    let last = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    v.extend([
        Value::from(u128::from(u64::MAX)),
        Value::from(1u128 << 63),
        Value::from(u128::MAX),
        Value::from(i128::MIN),
        Value::integer(last).expect("2^256 - 1"),
        Value::integer(&format!("-{two_255}")).expect("-2^255"),
        Value::float128("1E4932").expect("a FLOAT128"),
        Value::float128("-1E-4965").expect("a subnormal FLOAT128"),
        Value::float256("0.1").expect("a FLOAT256"),
        Value::float256("1E78913").expect("a FLOAT256"),
    ]);
    v
}

/// The edge cases, then `n` seeded values: of the generator's small
/// domains, and of the whole range of each type.
fn values(rng: &mut ChaCha8Rng, n: usize) -> Vec<Value> {
    let mut v = edge_values();
    let zones = [
        "Europe/Lisbon",
        "America/New_York",
        "Asia/Kolkata",
        "Australia/Lord_Howe",
        "UTC",
        "Pacific/Apia",
        "Africa/Casablanca",
        "America/St_Johns",
        "Asia/Tehran",
        "Etc/GMT+3",
    ];
    for _ in 0..n {
        let kind = rng.random_range(0..PROPERTY_KINDS + 8);
        v.push(match kind.checked_sub(PROPERTY_KINDS) {
            None => property_value(rng, kind),
            Some(0) => Value::Float(f64::from_bits(rng.random())),
            Some(1) => {
                let len = rng.random_range(0..40);
                s(&(0..len).map(|_| rng.random::<char>()).collect::<String>())
            }
            Some(k) => {
                let (lo, hi) = (Timestamp::MIN.as_second(), Timestamp::MAX.as_second());
                // Half of them in the years that zone tables cover.
                let sec = if rng.random() {
                    rng.random_range(lo + 200_000..hi - 200_000)
                } else {
                    rng.random_range(-4_000_000_000i64..4_000_000_000)
                };
                let ts =
                    Timestamp::new(sec, rng.random_range(0..1_000_000_000)).expect("an instant");
                let ts = if rng.random() {
                    ts
                } else {
                    Timestamp::new(sec, 0).expect("an instant")
                };
                let local = ts.to_zoned(TimeZone::UTC).datetime();
                match k {
                    2 => Value::Date(local.date()),
                    3 => Value::LocalDateTime(local),
                    4 => offset_at(ts, rng.random_range(-93_599..=93_599)),
                    5 => {
                        let z =
                            TimeZone::get(zones[rng.random_range(0..zones.len())]).expect("a zone");
                        Value::ZonedDateTime(Box::new(ZonedDateTime::new(ts.to_zoned(z))))
                    }
                    6 => Value::ZonedTime(ZonedTime {
                        time: local.time(),
                        offset: rng.random_range(-93_599..=93_599),
                    }),
                    _ => IsoDuration::new(
                        rng.random_range(-1_000_000..1_000_000),
                        rng.random_range(-1_000_000..1_000_000),
                        sec,
                        rng.random_range(-999_999_999..=999_999_999),
                    )
                    .expect("a duration")
                    .into(),
                }
            }
        });
    }
    v
}

/// `t` as a GQL character string literal: the two characters that need it
/// escaped, or every character by its code point.
fn text(t: &str, escaped: bool) -> String {
    let mut out = String::from("'");
    for c in t.chars() {
        match (escaped, c) {
            (false, '\'') => out.push_str("\\'"),
            (false, '\\') => out.push_str("\\\\"),
            (false, '\n') => out.push_str("\\n"),
            (false, '\r') => out.push_str("\\r"),
            (false, c) => out.push(c),
            (true, c) if (c as u32) < 0x1_0000 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            (true, c) => {
                let _ = write!(out, "\\U{:06X}", c as u32);
            }
        }
    }
    out.push('\'');
    out
}

/// The GQL text of `v`, written from the standard's grammar, or `None` for
/// a value without one (NaN and the infinities).
fn literal(v: &Value, escaped: bool) -> Option<String> {
    let float = |x: f64| x.is_finite().then(|| format!("{x:e}").replace('e', "E"));
    let offset = |o: i32| {
        let a = o.unsigned_abs();
        let sign = if o < 0 { '-' } else { '+' };
        let mut t = format!("{sign}{:02}:{:02}", a / 3600, a / 60 % 60);
        if !a.is_multiple_of(60) {
            let _ = write!(t, ":{:02}", a % 60);
        }
        t
    };
    Some(match v {
        Value::Null => "NULL".to_owned(),
        Value::Bool(b) => if *b { "TRUE" } else { "false" }.to_owned(),
        Value::Int(i) => i.to_string(),
        Value::Float(x) => float(*x)?,
        Value::String(t) => text(t, escaped),
        Value::Date(d) => format!("DATE '{d}'"),
        Value::LocalTime(t) => format!("TIME '{t}'"),
        Value::LocalDateTime(d) => format!("DATETIME '{d}'"),
        Value::ZonedTime(z) => format!("TIME '{}{}'", z.time(), offset(z.offset_seconds())),
        Value::ZonedDateTime(z) => {
            let o = z.zoned().offset().seconds();
            // RFC 9557 rounds an offset with seconds; ISO 8601 does not.
            let zone = z.zone_name().map(|n| format!("[{n}]")).unwrap_or_default();
            format!("DATETIME '{}{}{zone}'", z.zoned().datetime(), offset(o))
        }
        Value::Duration(d) => {
            // The seconds and the nanoseconds have one sign in the text.
            let whole = i128::from(d.seconds()) * 1_000_000_000 + i128::from(d.nanos());
            let sign = if whole < 0 { "-" } else { "" };
            let (sec, nanos) = (whole.abs() / 1_000_000_000, whole.abs() % 1_000_000_000);
            format!(
                "DURATION 'P{}M{}DT{sign}{sec}.{nanos:09}S'",
                d.months(),
                d.days()
            )
        }
        Value::List(items) => {
            let items: Option<Vec<String>> = items.iter().map(|i| literal(i, escaped)).collect();
            format!("[{}]", items?.join(", "))
        }
        Value::Numeric(n) => match &n.0 {
            Num::Int(i) => i.to_string(),
            Num::Decimal(d) => format!("{d}M"),
            // A literal without a type is of FLOAT64.
            Num::Float(_) => return None,
        },
        Value::Bytes(b) => {
            let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
            format!("X'{hex}'")
        }
        Value::Record(fields) => {
            let field = |(n, x): &(crate::sync::Arc<str>, Value)| {
                Some(format!("`{n}`: {}", literal(x, escaped)?))
            };
            let fields: Option<Vec<String>> = fields.iter().map(field).collect();
            format!("RECORD {{{}}}", fields?.join(", "))
        }
        // A point is made by a procedure.
        Value::Point(_) => return None,
        Value::Node(_) | Value::Edge(_) | Value::Path(_) => return None,
        Value::Graph(_) | Value::Table(_) => return None,
    })
}

pub(super) async fn rows(
    s: &Session,
    gql: &str,
    p: &[(&str, Value)],
) -> Result<Vec<Vec<Value>>, Error> {
    let p: Parameters = p
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let mut st = s.execute(gql, p).await?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await? {
        out.push(r);
    }
    Ok(out)
}

pub(super) fn short(v: &impl std::fmt::Debug) -> String {
    let t = format!("{v:?}");
    if t.len() > 300 {
        format!("{}…", t.chars().take(300).collect::<String>())
    } else {
        t
    }
}

/// The differences found, listed at the end of the test.
#[derive(Default)]
pub(super) struct Wrong(Vec<String>);

impl Wrong {
    pub(super) fn add(&mut self, what: impl Into<String>) {
        self.0.push(what.into());
    }

    /// `got` must be the single value `want`.
    pub(super) fn one(&mut self, how: &str, want: &Value, got: &Result<Vec<Vec<Value>>, Error>) {
        match got {
            Ok(r) if matches!(&r[..], [row] if row.len() == 1 && bit_eq(&row[0], want)) => {}
            Ok(r) => self.add(format!("{how}: {} came out as {}", short(want), short(r))),
            Err(e) => self.add(format!(
                "{how}: {} is refused: {}",
                short(want),
                short(&e.to_string())
            )),
        }
    }

    pub(super) fn end(self) {
        let n = self.0.len();
        let shown: Vec<_> = self.0.into_iter().take(40).collect();
        assert!(n == 0, "{n} wrong:\n{}", shown.join("\n"));
    }
}

/// The values in one graph: node `i` has `uid` `i` and `v` its value, and
/// an edge to the next node with the same value.
fn graph_of(values: &[Value]) -> ModelGraph {
    let mut g = ModelGraph::default();
    for (i, v) in values.iter().enumerate() {
        let i = i as i64;
        let v = BTreeMap::from([("v".to_owned(), v.clone())]);
        let mut props = v.clone();
        props.insert("uid".to_owned(), Value::Int(i));
        let labels = ["V".to_owned()].into();
        g.nodes.insert(i, ModelNode { labels, props });
        g.edges.push(ModelEdge {
            src: i,
            ty: "E".to_owned(),
            props: v,
            dst: (i + 1) % values.len() as i64,
        });
    }
    g
}

/// The first difference between `want` and the graph at `path`.
fn differs(db: &Database, path: &str, want: &ModelGraph) -> Option<String> {
    let got = DbState::read(&db.engine_handle()).and_then(|s| s.model());
    match got {
        Err(e) => Some(e),
        Ok(got) => {
            let of = |g: &ModelGraph| GraphModel {
                graphs: [("g".to_owned(), g.clone())].into(),
                schema: BTreeMap::new(),
            };
            match got.graphs.get(path) {
                None => Some(format!("no graph {path}")),
                Some(g) => of(want).diff(&of(g)),
            }
        }
    }
}

/// Exports the graph at `from` in `format` and imports it into a new graph
/// with `mode`; the path of the new graph, or the refusal.
async fn through(
    s: &Session,
    dir: &Path,
    from: &str,
    format: Format,
    mode: ImportMode,
    n: usize,
) -> Result<String, Error> {
    let files = match format {
        Format::Csv => vec![format!("{n}-nodes.csv"), format!("{n}-edges.csv")],
        _ => vec![format!("{n}.x")],
    };
    let names: Vec<&str> = files.iter().map(String::as_str).collect();
    s.export(ExportScope::Graph(from.to_owned()), format, dir, &names)
        .await?;
    let name = format!("t{n}");
    rows(s, &format!("CREATE GRAPH {name} ANY"), &[]).await?;
    let (path, report) = (graph_path(&name), format!("{n}.report"));
    let mut req = match format {
        Format::Csv => ImportRequest::csv(
            &path,
            dir,
            vec![InputFile::new(names[0])],
            vec![InputFile::new(names[1])],
            &report,
        ),
        f => ImportRequest::new(f, ImportTarget::Graph(path.clone()), dir, names[0], &report),
    };
    req.mode = mode;
    let r = s.import(req).await;
    for f in names {
        std::fs::remove_file(dir.join(f)).expect("delete an export");
    }
    r.map(|_| path)
}

pub(super) async fn new_database(ctx: &mut TestContext) -> (Database, Session) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let db = ctx.new_database().await;
    let s = db.session(OWNER, None, None).await.expect("a session");
    (db, s)
}

/// Seeded values above the edge cases, more when nightly.
fn budget(ctx: &mut TestContext, n: usize) -> usize {
    let n = ctx.at_least(n);
    if ctx.config.nightly { n * 30 } else { n }
}

lpg_test! {
    /// Parameters, `INSERT`, `SET` and literals, read back as rows, through
    /// sorts and groups that spill, by a scan, after a reopen, a restore
    /// and a migration, and through every format and both import modes.
    async fn every_value_comes_out_as_it_went_in(ctx) {
        let n = budget(ctx, 60);
        let vs = values(&mut ctx.stream("values"), n);
        let (db, s) = new_database(ctx).await;
        let mut wrong = Wrong::default();
        for (i, v) in vs.iter().enumerate() {
            let u = Value::Int(i as i64);
            let p = [("u", u.clone()), ("v", v.clone())];
            // A third by INSERT, a third by SET, a third by SET of the
            // whole node; the value alone goes through as a parameter.
            let r = match i % 3 {
                0 => rows(&s, "INSERT (:V {uid: $u, v: $v})", &p).await,
                k => {
                    rows(&s, "INSERT (:V {uid: $u})", &p[..1]).await.expect("insert a node");
                    let set = ["SET n.v = $v", "SET n = {uid: $u, v: $v}"][k - 1];
                    rows(&s, &format!("MATCH (n:V) WHERE n.uid = $u {set}"), &p).await
                }
            };
            if let Err(e) = r {
                wrong.add(format!("{} is refused: {e}", short(v)));
            }
            let echo = rows(&s, "RETURN $v AS v", &p[1..]).await;
            wrong.one("a parameter", v, &echo);
        }
        // What a property cannot hold is refused, never changed (IV011).
        for v in [
            list(vec![Value::Int(1), Value::Float(1.0)]),
            list(vec![Value::Int(1), Value::Null]),
            list(vec![list(vec![])]),
            Value::Record(vec![(Arc::from("a"), Value::Int(1))].into()),
        ] {
            for gql in ["INSERT (:W {v: $v})", "MATCH (n:V) WHERE n.uid = 0 SET n.v = $v"] {
                match rows(&s, gql, &[("v", v.clone())]).await {
                    Err(e) if e.code() == "22G03" => {}
                    r => wrong.add(format!("{gql} of {}: {}", short(&v), short(&r))),
                }
            }
        }
        let len = vs.len() as i64;
        for (i, v) in vs.iter().enumerate() {
            let i = i as i64;
            let p = [("a", Value::Int(i)), ("b", Value::Int((i + 1) % len)), ("v", v.clone())];
            let r = rows(
                &s,
                "MATCH (a:V), (b:V) WHERE a.uid = $a AND b.uid = $b INSERT (a)-[:E {v: $v}]->(b)",
                &p,
            )
            .await;
            if let Err(e) = r {
                wrong.add(format!("an edge with {} is refused: {e}", short(v)));
            }
        }
        let want = graph_of(&vs);
        if let Some(d) = differs(&db, DEFAULT_GRAPH_PATH, &want) {
            wrong.add(format!("after the writes: {}", short(&d)));
        }
        for spill in [None, Some(MIN_MEMORY)] {
            *db.engine_handle().core().spill_quota_override.lock().expect("a lock") = spill;
            for gql in [
                "MATCH (n:V) RETURN n.uid AS u, n.v AS v",
                "MATCH (n:V) RETURN n.uid AS u, n.v AS v ORDER BY v",
                "MATCH (n:V) RETURN n.uid AS u, n.v AS v ORDER BY u DESC",
                "MATCH (n:V) RETURN DISTINCT n.uid AS u, n.v AS v",
                "MATCH (n:V) RETURN n.uid AS u, COLLECT_LIST(n.v) AS v",
                "MATCH ()-[e:E]->(n:V), (m:V) WHERE m.uid = n.uid RETURN m.uid AS u, m.v AS v",
                "MATCH (n:V)-[e:E]->() RETURN n.uid AS u, e.v AS v",
                "MATCH (n:V) RETURN n.uid AS u, [n.v, NULL] AS v",
            ] {
                let mut got = match rows(&s, gql, &[]).await {
                    Ok(r) => r,
                    Err(e) => {
                        wrong.add(format!("{gql} (spill {spill:?}): {e}"));
                        continue;
                    }
                };
                got.sort_by_key(|r| if let Value::Int(i) = r[0] { i } else { -1 });
                if got.len() != vs.len() {
                    wrong.add(format!("{gql} (spill {spill:?}): {} rows of {len}", got.len()));
                    continue;
                }
                for (i, r) in got.iter().enumerate() {
                    let v = match &r[1] {
                        Value::List(x) if gql.contains("LIST(") || gql.contains("NULL]") => &x[0],
                        x => x,
                    };
                    if r[0] != Value::Int(i as i64) || !bit_eq(v, &vs[i]) {
                        wrong.add(format!(
                            "{gql} (spill {spill:?}): {} came out as {}",
                            short(&vs[i]),
                            short(r)
                        ));
                    }
                }
            }
        }
        *db.engine_handle().core().spill_quota_override.lock().expect("a lock") = None;

        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        let mut n = 0;
        for format in FORMATS {
            for mode in MODES {
                n += 1;
                match through(&s, &dir, DEFAULT_GRAPH_PATH, format, mode, n).await {
                    Err(e) => wrong.add(format!("{format:?} {mode:?} is refused: {}", short(&e.to_string()))),
                    Ok(path) => {
                        if let Some(d) = differs(&db, &path, &want) {
                            wrong.add(format!("{format:?} {mode:?}: {}", short(&d)));
                        }
                        rows(&s, &format!("DROP GRAPH t{n}"), &[]).await.expect("drop a graph");
                    }
                }
            }
        }

        let artefact = ctx.temp_dir().join("backup");
        std::fs::create_dir(&artefact).expect("a directory");
        db.backup(&artefact).await.expect("a backup");
        let back = ctx.restore_database(&artefact).await;
        if let Some(d) = differs(&back, DEFAULT_GRAPH_PATH, &want) {
            wrong.add(format!("after a restore: {}", short(&d)));
        }
        back.close().await.expect("close");
        let location = db.inner.location.clone();
        drop(s);
        db.close().await.expect("close");
        let db = ctx.open_database(&location).await;
        if let Some(d) = differs(&db, DEFAULT_GRAPH_PATH, &want) {
            wrong.add(format!("after a reopen: {}", short(&d)));
        }
        db.close().await.expect("close");
        // A migration rewrites every page of a copy.
        let old = ctx.temp_dir().join("old");
        std::fs::create_dir(&old).expect("a directory");
        crate::test_support::copy_dir(&location, &old);
        downgrade_to_format_0(&old);
        assert!(migrate_with(&old, &FsStorage, &TEST_FORMATS).expect("migrate").is_some());
        let db = ctx.open_database(&old).await;
        if let Some(d) = differs(&db, DEFAULT_GRAPH_PATH, &want) {
            wrong.add(format!("after a migration: {}", short(&d)));
        }
        let problems = db.check_integrity().await.expect("the check").problems;
        assert!(problems.is_empty(), "{problems:?}");
        db.close().await.expect("close");
        wrong.end();
    }
}

lpg_test! {
    /// A literal is the value it writes, alone, as a property, and nested
    /// in lists and records.
    async fn every_literal_is_its_value(ctx) {
        let n = budget(ctx, 60);
        let mut rng = ctx.stream("literals");
        let mut vs = values(&mut rng, n);
        let stored = vs.len();
        vs.extend((0..n).map(|_| random_value(&mut rng, 0)));
        let (db, s) = new_database(ctx).await;
        let mut wrong = Wrong::default();
        let mut written = 0;
        for (i, v) in vs.iter().enumerate() {
            for escaped in [false, true] {
                let Some(l) = literal(v, escaped) else { continue };
                written += 1;
                wrong.one(&format!("the literal {}", short(&l)), v, &rows(&s, &format!("RETURN {l} AS v"), &[]).await);
                let nested = format!("RETURN [{l}, [{l}]] AS v");
                let both = list(vec![v.clone(), list(vec![v.clone()])]);
                wrong.one("nested literals", &both, &rows(&s, &nested, &[]).await);
                if i < stored {
                    let insert = format!("INSERT (:L {{k: {}, v: {l}}})", 2 * i + usize::from(escaped));
                    if let Err(e) = rows(&s, &insert, &[]).await {
                        wrong.add(format!("INSERT of {}: {e}", short(&l)));
                        continue;
                    }
                    let k = Value::Int((2 * i + usize::from(escaped)) as i64);
                    let got = rows(&s, "MATCH (n:L) WHERE n.k = $k RETURN n.v AS v", &[("k", k)]).await;
                    wrong.one("a literal inserted", v, &got);
                }
            }
        }
        assert!(written > vs.len(), "{written} literals of {} values", vs.len());
        drop(s);
        db.close().await.expect("close");
        wrong.end();
    }
}

lpg_test! {
    /// A seek in an index gives the rows that the same condition gives
    /// without one, for every value and every comparison, and finds the
    /// value itself.
    async fn an_index_finds_what_a_scan_finds(ctx) {
        let n = budget(ctx, 40);
        let mut vs = values(&mut ctx.stream("indexed"), n);
        // An index key has at most 1 000 bytes; a longer one is refused
        // when it is written, which `long` below checks.
        let size = |v: &Value| format!("{v:?}").len();
        let long: Vec<Value> = vs.iter().filter(|v| size(v) > 900).take(4).cloned().collect();
        vs.retain(|v| size(v) <= 900);
        let (db, s) = new_database(ctx).await;
        let early = ctx.next_in(0..2u8) == 0;
        let mut wrong = Wrong::default();
        let index = async || {
            let id = s
                .create_index(DEFAULT_GRAPH_PATH, IndexKind::Range, Entity::Node, "I", &["v"])
                .await
                .expect("an index");
            let e = db.engine_handle();
            e.wait_index(id).expect("the index is built");
        };
        if early {
            index().await;
        }
        for (i, v) in vs.iter().enumerate() {
            let p = [("u", Value::Int(i as i64)), ("v", v.clone())];
            for l in ["I", "J"] {
                rows(&s, &format!("INSERT (:{l} {{uid: $u, v: $v}})"), &p).await.expect("insert");
            }
        }
        if !early {
            index().await;
        }
        let plan = s
            .explain("MATCH (n:I) WHERE n.v = $v RETURN n.uid AS u", [("v".to_owned(), Value::Int(1))].into())
            .await
            .expect("a plan");
        assert!(format!("{plan:?}").contains("NodeIndexSeek"), "{plan:?}");
        let ask = async |l: &str, how: &str, p: &[(&str, Value)]| -> Result<Vec<i64>, String> {
            let gql = format!("MATCH (n:{l}) WHERE {how} RETURN n.uid AS u");
            let r = rows(&s, &gql, p).await.map_err(|e| e.code().to_owned())?;
            let mut u: Vec<i64> =
                r.iter().map(|r| if let Value::Int(i) = r[0] { i } else { -1 }).collect();
            u.sort_unstable();
            Ok(u)
        };
        for (i, v) in vs.iter().enumerate() {
            let w = vs[(i * 31 + 7) % vs.len()].clone();
            let p = [("v", v.clone()), ("w", w)];
            for (how, used) in [
                ("n.v = $v", 1), ("n.v < $v", 1), ("n.v <= $v", 1), ("n.v > $v", 1),
                ("n.v >= $v", 1), ("n.v >= $v AND n.v <= $w", 2), ("n.v > $v AND n.v < $w", 2),
            ] {
                let (a, b) = (ask("I", how, &p[..used]).await, ask("J", how, &p[..used]).await);
                if a != b {
                    wrong.add(format!("{how}, {} {}: the index {a:?}, the scan {b:?}", short(v), short(&p[used - 1].1)));
                }
                // A value equals itself unless it holds a NaN.
                let nan = format!("{v:?}").contains("NaN");
                if how == "n.v = $v" && !nan && !b.is_ok_and(|b| b.contains(&(i as i64))) {
                    wrong.add(format!("{} does not find itself", short(v)));
                }
            }
        }
        for v in long {
            let p = [("v", v.clone())];
            // Refused, or found.
            if rows(&s, "INSERT (:I {uid: -1, v: $v})", &p).await.is_ok() {
                let got = rows(&s, "MATCH (n:I) WHERE n.v = $v RETURN n.v AS v", &p).await;
                wrong.one("a long value in an index", &v, &got);
                rows(&s, "MATCH (n:I) WHERE n.uid = -1 DELETE n", &[]).await.expect("delete");
            }
        }
        let problems = db.check_integrity().await.expect("the check").problems;
        assert!(problems.is_empty(), "{problems:?}");
        drop(s);
        db.close().await.expect("close");
        wrong.end();
    }
}

/// `name` as a delimited identifier, its line ends escaped: the grammar has
/// none in a quoted sequence.
pub(super) fn quote(name: &str) -> String {
    names::quote(name).replace('\n', "\\n").replace('\r', "\\r")
}

/// Names that a quoted identifier can write: pairs that only their bytes
/// tell apart, what the formats give a meaning, and the longest.
fn edge_names() -> Vec<String> {
    let mut v: Vec<String> = [
        "a",
        "A",
        "a ",
        " a",
        " ",
        "  ",
        "é",
        "e\u{301}",
        "\u{e9}\u{200b}",
        "ﬁ",
        "fi",
        "ß",
        "SS",
        "İ",
        "i",
        "\u{feff}a",
        "\u{200d}",
        "𝄞",
        "\u{10ffff}",
        "\u{1}",
        "\t",
        "\n",
        "\r",
        "\r\n",
        "\u{7f}",
        "\u{85}",
        "\u{2028}",
        "\u{fffe}",
        "\u{ffff}",
        "`",
        "``",
        "'",
        "\"",
        "\\",
        "\\u0041",
        "a;b",
        ";",
        "a:b",
        ":",
        ":ID",
        ":LABEL",
        ":TYPE",
        ":START_ID",
        "a:int",
        "a:lpg:INTEGER",
        "id",
        "_id",
        "_labels",
        "labels",
        "label",
        "type",
        "properties",
        "start",
        "end",
        "key",
        "$lpg_type",
        "$value",
        "node",
        "edge",
        "a,b",
        "a\"b",
        "<",
        "&",
        "]]>",
        "a.b",
        "a/b",
        "..",
        "0",
        "NULL",
        "null",
        "true",
    ]
    .iter()
    .map(|x| (*x).to_owned())
    .collect();
    v.push("n".repeat(989));
    v.push("é".repeat(494));
    v
}

lpg_test! {
    /// Labels, edge types, property and graph names come out as they went
    /// in, or the way that cannot carry them refuses them.
    async fn every_name_comes_out_as_it_went_in(ctx) {
        // Four times more when nightly, not thirty: each import takes a run of
        // pages at the end of the data file (TS-05 Build pages), and the
        // files may be in memory.
        let n = ctx.at_least(10);
        let n = if ctx.config.nightly { n * 4 } else { n };
        let mut rng = ctx.stream("names");
        let mut names = edge_names();
        for _ in 0..n {
            let class = NameClass::ALL[rng.random_range(0..NameClass::ALL.len())];
            names.push(name_of(&mut rng, class));
        }
        names.retain(|n| n != "uid");
        names.sort();
        names.dedup();
        // The import of a dump creates every graph in one commit, whose
        // pages it reserves: here a graph per name.
        let floor = (64 << 20).max(names.len() as u64 * (256 << 10));
        ctx.env().suppress(Suppress::CapBelow(floor));
        let (db, s) = new_database(ctx).await;
        let mut wrong = Wrong::default();
        let mut want = ModelGraph::default();
        for (i, name) in names.iter().enumerate() {
            let (q, i) = (quote(name), i as i64);
            // The next name with it, so that two are told apart in one node.
            let other = &names[(i as usize + 1) % names.len()];
            let o = quote(other);
            let gql = format!(
                "INSERT (:{q}&{o} {{uid: {i}, {q}: {i}, {o}: 'x'}})-[:{q} {{{q}: {i}}}]->\
                 (:{q} {{uid: {}}})",
                i + 10_000
            );
            if let Err(e) = rows(&s, &gql, &[]).await {
                wrong.add(format!("the name {name:?} is refused: {e}"));
                continue;
            }
            want.nodes.insert(i, ModelNode {
                labels: [name.clone(), other.clone()].into(),
                props: [
                    ("uid".to_owned(), Value::Int(i)),
                    (name.clone(), Value::Int(i)),
                    (other.clone(), s_value()),
                ]
                .into(),
            });
            want.nodes.insert(i + 10_000, ModelNode {
                labels: [name.clone()].into(),
                props: [("uid".to_owned(), Value::Int(i + 10_000))].into(),
            });
            want.edges.push(ModelEdge {
                src: i,
                ty: name.clone(),
                props: [(name.clone(), Value::Int(i))].into(),
                dst: i + 10_000,
            });
            let got = rows(&s, &format!("MATCH (n:{q})-[e:{q}]->() RETURN n.{q} AS v"), &[]).await;
            wrong.one(&format!("the name {name:?}"), &Value::Int(i), &got);
        }
        if let Some(d) = differs(&db, DEFAULT_GRAPH_PATH, &want) {
            wrong.add(format!("after the writes: {}", short(&d)));
        }
        let mut paths = Vec::new();
        for name in &names {
            let q = quote(name);
            match rows(&s, &format!("CREATE GRAPH {q} ANY"), &[]).await {
                // FR-CAT-006: `/` separates the names of a path.
                Err(e) if e.code() == "22N11" && name.contains('/') => {}
                Err(e) => wrong.add(format!("the graph name {name:?} is refused: {e}")),
                Ok(_) => paths.push(name.clone()),
            }
        }
        let graphs = |db: &Database| -> Vec<String> {
            let st = DbState::read(&db.engine_handle()).expect("the state");
            let mut g: Vec<String> = st
                .objects
                .iter()
                .filter(|o| o.3 == crate::catalog::Kind::Graph && o.2 != "lpg")
                .map(|o| o.2.clone())
                .collect();
            g.sort();
            g
        };
        if graphs(&db) != paths {
            wrong.add(format!("the graphs are {:?}", graphs(&db)));
        }
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        s.export(ExportScope::Database, Format::Dump, &dir, &["db.dump"]).await.expect("a dump");
        let copy = ctx.new_database().await;
        let t = copy.session(OWNER, None, None).await.expect("a session");
        let req = ImportRequest::new(Format::Dump, ImportTarget::Database, &dir, "db.dump", "db.report");
        t.import(req).await.expect("import the dump");
        drop(t);
        if let Some(d) = differs(&copy, DEFAULT_GRAPH_PATH, &want) {
            wrong.add(format!("the dump: {}", short(&d)));
        }
        if graphs(&copy) != paths {
            wrong.add(format!("the dump: the graphs are {:?}", graphs(&copy)));
        }
        copy.close().await.expect("close");
        for name in &paths {
            rows(&s, &format!("DROP GRAPH {}", quote(name)), &[]).await.expect("drop a graph");
        }
        // Each name alone, so that one a format refuses hides no other.
        let mut refused: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut n = 0;
        for format in FORMATS {
            for (i, name) in names.iter().enumerate() {
                let i = i as i64;
                let q = quote(name);
                let from = format!("f{n}");
                rows(&s, &format!("CREATE GRAPH {from} ANY"), &[]).await.expect("a graph");
                let insert = format!(
                    "USE {from} INSERT (:{q} {{uid: 1, {q}: {i}}})-[:{q} {{{q}: {i}}}]->(:{q}&b {{uid: 2}})"
                );
                rows(&s, &insert, &[]).await.expect("insert");
                let one = |v: &[(&str, Value)]| -> BTreeMap<String, Value> {
                    v.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
                };
                let want = ModelGraph {
                    nodes: [
                        (1, ModelNode {
                            labels: [name.clone()].into(),
                            props: one(&[("uid", Value::Int(1)), (name, Value::Int(i))]),
                        }),
                        (2, ModelNode {
                            labels: [name.clone(), "b".to_owned()].into(),
                            props: one(&[("uid", Value::Int(2))]),
                        }),
                    ]
                    .into(),
                    edges: vec![ModelEdge {
                        src: 1,
                        ty: name.clone(),
                        props: one(&[(name, Value::Int(i))]),
                        dst: 2,
                    }],
                };
                let mode = MODES[n % 2];
                n += 1;
                match through(&s, &dir, &graph_path(&from), format, mode, n).await {
                    Err(e) if e.code() == "22N11" => {
                        refused.entry(format!("{format:?}")).or_default().push(name.clone());
                    }
                    Err(e) => wrong.add(format!("{format:?} {mode:?} {name:?}: {e}")),
                    Ok(path) => {
                        if let Some(d) = differs(&db, &path, &want) {
                            wrong.add(format!("{format:?} {mode:?} {name:?}: {}", short(&d)));
                        }
                        rows(&s, &format!("DROP GRAPH t{n}"), &[]).await.expect("drop a graph");
                    }
                }
                rows(&s, &format!("DROP GRAPH {from}"), &[]).await.expect("drop a graph");
            }
        }
        eprintln!("NOTE: names refused with 22N11: {}", short(&refused));
        assert!(!refused.contains_key("Dump"), "{refused:?}");
        drop(s);
        db.close().await.expect("close");
        wrong.end();
    }
}

/// The second property of a node of the names test.
fn s_value() -> Value {
    Value::string("x")
}

//! Tests of the wire layer (rmp #511).
//!
//! No expected byte comes from lpg's own encoder. Each table names its
//! source:
//!
//! - **D-PS**: <https://neo4j.com/docs/bolt/current/packstream/>, **D-HS**:
//!   `bolt/handshake/` and **D-BOLTMSG**: `bolt/message/` beside it, read
//!   2026-12-24;
//! - **Go driver**: `neo4j/internal/packstream/packstream_test.go` of
//!   neo4j-go-driver @ `3e4c961` (Apache-2.0);
//! - **Neo4j**: bytes that `neo4j:2026.09.0` sent on 2026-12-24 (rmp #509).

use std::collections::BTreeSet;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::framing::{Dechunker, MAX_CHUNK, frame, no_op};
use super::handshake::{Client, MAGIC, Server, Step};
use super::packstream::{self as ps, Item, Limits, Reader};
use super::value::{self, Contents, Data, EdgeContent, NodeContent, PathStep, Vector};
use super::{Version, WireError};
use crate::error::Error;
use crate::sync::Arc;
use crate::test_support::r#gen::{bolt as generate, values};
use crate::test_support::lpg_test;
use crate::types::lexical::bit_eq;
use crate::types::{IsoDuration, Srid, Value, ZonedDateTime, ZonedTime, limits};

const V5: Version = Version::new(5, 8);
const V60: Version = Version::new(6, 0);
const V61: Version = Version::new(6, 1);

/// The bytes of a text of hexadecimal digits; spaces are ignored.
fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|b| char::from(b).to_digit(16).expect("a hexadecimal digit") as u8)
        .collect();
    let (pairs, odd) = digits.as_chunks::<2>();
    assert!(odd.is_empty(), "{text}");
    pairs.iter().map(|[h, l]| h << 4 | l).collect()
}

fn encoded(v: &Value, version: Version) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    value::encode(&mut out, v, version, None, usize::MAX).map(|()| out)
}

fn decoded(bytes: &[u8], version: Version) -> Result<Data, WireError> {
    let mut r = Reader::new(bytes, version, Limits::AUTHENTICATED);
    let d = r.data()?;
    r.finish().map(|()| d)
}

fn parameter(bytes: &[u8], version: Version) -> Result<Value, WireError> {
    let mut r = Reader::new(bytes, version, Limits::AUTHENTICATED);
    let v = r.parameter()?;
    r.finish().map(|()| v)
}

/// Checks that `v` is written as `bytes`, and `bytes` read as `v`, on every
/// version.
#[track_caller]
fn both_ways(v: &Value, bytes: &[u8]) {
    for version in Version::SUPPORTED {
        assert_eq!(encoded(v, version).as_deref(), Ok(bytes), "{version:?}");
        let back = parameter(bytes, version).expect("a value");
        assert!(bit_eq(&back, v), "{version:?}: {back:?}");
    }
}

fn strings(n: usize) -> Value {
    Value::String(Arc::from("a".repeat(n)))
}

// ---- PackStream ----

#[test]
#[expect(clippy::approx_constant, reason = "the driver's own value")]
fn scalars_have_the_documented_bytes() {
    let string = |s: &str| Value::string(s);
    let bytes = |b: &[u8]| Value::Bytes(Arc::from(b));
    // D-PS, "Integer", "Float", "Bytes" and "String".
    let documented = [
        (Value::Int(42), "2A"),
        (Value::Int(i64::MIN), "CB 80 00 00 00 00 00 00 00"),
        (Value::Int(i64::MAX), "CB 7F FF FF FF FF FF FF FF"),
        (Value::Float(1.23), "C1 3F F3 AE 14 7A E1 47 AE"),
        (bytes(&[]), "CC 00"),
        (bytes(&[1, 2, 3]), "CC 03 01 02 03"),
        (string(""), "80"),
        (string("A"), "81 41"),
        (
            string("ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
            "D0 1A 41 42 43 44 45 46 47 48 49 4A 4B 4C 4D 4E 4F 50 51 52 53 54 55 56 57 58 59 5A",
        ),
        (
            string("Größenmaßstäbe"),
            "D0 12 47 72 C3 B6 C3 9F 65 6E 6D 61 C3 9F 73 74 C3 A4 62 65",
        ),
        (Value::Null, "C0"),
        (Value::Bool(false), "C2"),
        (Value::Bool(true), "C3"),
    ];
    // Go driver, lines 299 to 389: the edges of every width.
    let driver = [
        (Value::Float(0.0), "C1 00 00 00 00 00 00 00 00"),
        (Value::Float(3.14), "C1 40 09 1E B8 51 EB 85 1F"),
        (Value::Int(-17), "C8 EF"),
        (Value::Int(-128), "C8 80"),
        (Value::Int(-129), "C9 FF 7F"),
        (Value::Int(-32_768), "C9 80 00"),
        (Value::Int(-32_769), "CA FF FF 7F FF"),
        (Value::Int(-2_147_483_648), "CA 80 00 00 00"),
        (Value::Int(-2_147_483_649), "CB FF FF FF FF 7F FF FF FF"),
        (Value::Int(128), "C9 00 80"),
        (Value::Int(32_767), "C9 7F FF"),
        (Value::Int(32_768), "CA 00 00 80 00"),
        (Value::Int(2_147_483_647), "CA 7F FF FF FF"),
        (Value::Int(2_147_483_648), "CB 00 00 00 00 80 00 00 00"),
    ];
    for (v, b) in documented.iter().chain(&driver) {
        both_ways(v, &hex(b));
    }
    // D-PS, "Markers" of Integer: -16 to -1 are F0 to FF, 0 to 127 are 00
    // to 7F.
    for (first, marker) in [(-16i64, 0xF0u8), (0, 0x00)] {
        for i in 0..if first < 0 { 16 } else { 128 } {
            both_ways(&Value::Int(first + i64::from(i)), &[marker + i]);
        }
    }
}

#[test]
fn sizes_have_the_marker_of_their_width() {
    // Heads: Go driver, lines 408 to 490 and 600 to 616, and the tables of
    // D-PS; the tiny heads are D-PS "Markers" (80 to 8F, 90 to 9F, A0 to AF).
    let heads: [(usize, &str, &str, &str, &str); 7] = [
        (0, "CC 00", "80", "90", "A0"),
        (15, "CC 0F", "8F", "9F", "AF"),
        (16, "CC 10", "D0 10", "D4 10", "D8 10"),
        (255, "CC FF", "D0 FF", "D4 FF", "D8 FF"),
        (256, "CD 01 00", "D1 01 00", "D5 01 00", "D9 01 00"),
        (65_535, "CD FF FF", "D1 FF FF", "D5 FF FF", "D9 FF FF"),
        (
            65_536,
            "CE 00 01 00 00",
            "D2 00 01 00 00",
            "D6 00 01 00 00",
            "DA 00 01 00 00",
        ),
    ];
    for (n, bytes, string, list, map) in heads {
        let joined = |head: &str, body: Vec<u8>| [hex(head), body].concat();
        let v = Value::Bytes(vec![7u8; n].into());
        both_ways(&v, &joined(bytes, vec![7; n]));
        both_ways(&strings(n), &joined(string, vec![b'a'; n]));
        let v = Value::List(vec![Value::Int(1); n].into());
        both_ways(&v, &joined(list, vec![1; n]));
        // Keys of five digits: 85 and their text.
        let keys: Vec<String> = (0..n).map(|i| format!("{i:05}")).collect();
        let v = Value::Record(
            keys.iter()
                .map(|k| (Arc::from(k.as_str()), Value::Int(1)))
                .collect(),
        );
        let body = keys
            .iter()
            .flat_map(|k| [&[0x85], k.as_bytes(), &[1]].concat())
            .collect();
        both_ways(&v, &joined(map, body));
    }
    // D-PS, "Structure": B0 to BF, then the tag.
    for n in 0..16u8 {
        let mut out = Vec::new();
        ps::structure(&mut out, 0x71, n);
        out.extend(vec![0xC0; usize::from(n)]);
        assert_eq!(out[..2], [0xB0 + n, 0x71]);
        let mut r = Reader::new(&out, V5, Limits::AUTHENTICATED);
        assert_eq!(r.message(), Ok((0x71, usize::from(n))));
    }
}

#[test]
fn lists_and_dictionaries_have_the_documented_bytes() {
    // D-PS, "List" and "Dictionary".
    let ints = |r: std::ops::RangeInclusive<i64>| Value::List(r.map(Value::Int).collect());
    both_ways(&ints(1..=3), &hex("93 01 02 03"));
    let mixed = [Value::Int(1), Value::Float(2.0), Value::string("three")];
    both_ways(
        &Value::List(mixed.to_vec().into()),
        &hex("93 01 C1 40 00 00 00 00 00 00 00 85 74 68 72 65 65"),
    );
    both_ways(
        &ints(1..=40),
        &hex(
            "D4 28 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F 10 11 12 13 14
              15 16 17 18 19 1A 1B 1C 1D 1E 1F 20 21 22 23 24 25 26 27 28",
        ),
    );
    both_ways(
        &Value::Record(vec![(Arc::from("one"), Value::string("eins"))].into()),
        &hex("A1 83 6F 6E 65 84 65 69 6E 73"),
    );
    let letters = (b'A'..=b'Z').zip(1i64..);
    both_ways(
        &Value::Record(
            letters
                .map(|(l, i)| (Arc::from(char::from(l).to_string()), Value::Int(i)))
                .collect(),
        ),
        &hex(
            "D8 1A 81 41 01 81 42 02 81 43 03 81 44 04 81 45 05 81 46 06 81 47 07 81 48 08
              81 49 09 81 4A 0A 81 4B 0B 81 4C 0C 81 4D 0D 81 4E 0E 81 4F 0F 81 50 10
              81 51 11 81 52 12 81 53 13 81 54 14 81 55 15 81 56 16 81 57 17 81 58 18
              81 59 19 81 5A 1A",
        ),
    );
}

#[test]
fn longer_forms_are_read() {
    // D-PS, "Integer": the five forms of 42.
    for b in [
        "2A",
        "C8 2A",
        "C9 00 2A",
        "CA 00 00 00 2A",
        "CB 00 00 00 00 00 00 00 2A",
    ] {
        assert_eq!(parameter(&hex(b), V5), Ok(Value::Int(42)), "{b}");
    }
    for b in ["81 41", "D0 01 41", "D1 00 01 41", "D2 00 00 00 01 41"] {
        assert_eq!(parameter(&hex(b), V5), Ok(Value::string("A")), "{b}");
    }
}

#[test]
fn a_uuid_is_read_from_6_1_only() {
    // D-PS, "UUID"; the same bytes in the Go driver, line 423, and from
    // Neo4j on 6.1.
    let bytes = hex("E0 55 0E 84 00 E2 9B 41 D4 A7 16 44 66 55 44 00 00");
    let uuid: [u8; 16] = bytes[1..].try_into().expect("16 bytes");
    let mut out = Vec::new();
    ps::uuid(&mut out, &uuid);
    assert_eq!(out, bytes);
    assert_eq!(decoded(&bytes, V61), Ok(Data::Uuid(uuid)));
    assert_eq!(
        parameter(&bytes, V61),
        Err(WireError::Unsupported("a UUID"))
    );
    for version in Version::SUPPORTED.into_iter().filter(|v| *v < V61) {
        assert_eq!(
            decoded(&bytes, version),
            Err(WireError::Type("a reserved marker"))
        );
    }
}

#[test]
fn every_marker_is_read_or_refused_as_reserved() {
    // D-PS, "Marker table": the reserved markers. DC and DD, which Neo4j
    // reads as structures, are not in it.
    let reserved: BTreeSet<u8> = [
        0xC4..=0xC7,
        0xCF..=0xCF,
        0xD3..=0xD3,
        0xD7..=0xD7,
        0xDB..=0xDF,
        0xE1..=0xEF,
    ]
    .into_iter()
    .flatten()
    .collect();
    for marker in 0..=u8::MAX {
        // Enough zeros for any fixed width; the sizes read as zero.
        let bytes = [&[marker][..], &[0; 40]].concat();
        let item = Reader::new(&bytes, V61, Limits::AUTHENTICATED).item();
        assert_eq!(
            item.is_err(),
            reserved.contains(&marker),
            "{marker:02X}: {item:?}"
        );
    }
}

// ---- Structures ----

/// The values of `RETURN` statements and the bytes that Neo4j sent.
fn captured() -> Vec<(Value, &'static str)> {
    let point = |srid, c: &[f64]| values::point(srid, c);
    let duration = |m, d, s, n| Value::from(IsoDuration::new(m, d, s, n).expect("in range"));
    let time = |t: &str| t.parse().expect("a time");
    vec![
        (Value::Date("2024-02-29".parse().unwrap()), "B1 44 C9 4D 46"),
        (
            Value::Date("-000001-01-01".parse().unwrap()),
            "B1 44 CA FF F5 03 EB",
        ),
        (
            Value::LocalTime(time("12:34:56.789012345")),
            "B1 74 CB 00 00 29 32 7B 04 BF 79",
        ),
        (
            Value::ZonedTime(ZonedTime {
                time: time("12:34:56.789"),
                offset: 5400,
            }),
            "B2 54 CB 00 00 29 32 7B 04 8F 40 C9 15 18",
        ),
        (
            Value::ZonedTime(ZonedTime {
                time: time("00:00"),
                offset: 0,
            }),
            "B2 54 00 00",
        ),
        (
            Value::LocalDateTime("1969-12-31T23:59:59.5".parse().unwrap()),
            "B2 64 FF CA 1D CD 65 00",
        ),
        (
            values::offset_zoned("1970-01-01T02:15:00.000000042", 3600),
            "B3 49 C9 11 94 2A C9 0E 10",
        ),
        (
            values::zoned("1970-01-01T02:15:00.000000042+01:00[Europe/Paris]"),
            "B3 69 C9 11 94 2A 8C 45 75 72 6F 70 65 2F 50 61 72 69 73",
        ),
        (
            values::offset_zoned("2024-01-01T00:00", 0),
            "B3 49 CA 65 92 00 80 00 00",
        ),
        (
            values::zoned("2024-01-01T00:00+00:00[UTC]"),
            "B3 69 CA 65 92 00 80 00 83 55 54 43",
        ),
        (
            values::offset_zoned("1969-12-31T23:59:59.5", 0),
            "B3 49 FF CA 1D CD 65 00 00",
        ),
        (
            duration(14, 3, -1, 500_000_000),
            "B4 45 0E 03 FF CA 1D CD 65 00",
        ),
        (
            duration(0, 0, 0, -500_000_000),
            "B4 45 00 00 FF CA 1D CD 65 00",
        ),
        (
            point(Srid::Cartesian2D, &[1.5, -2.0]),
            "B3 58 C9 1C 23 C1 3F F8 00 00 00 00 00 00 C1 C0 00 00 00 00 00 00 00",
        ),
        (
            point(Srid::Cartesian3D, &[1.0, 2.0, 3.0]),
            "B4 59 C9 23 C5 C1 3F F0 00 00 00 00 00 00 C1 40 00 00 00 00 00 00 00
             C1 40 08 00 00 00 00 00 00",
        ),
        (
            point(Srid::Wgs84_2D, &[-9.1, 38.7]),
            "B3 58 C9 10 E6 C1 C0 22 33 33 33 33 33 33 C1 40 43 59 99 99 99 99 9A",
        ),
        (
            point(Srid::Wgs84_3D, &[-9.1, 38.7, 10.0]),
            "B4 59 C9 13 73 C1 C0 22 33 33 33 33 33 33 C1 40 43 59 99 99 99 99 9A
             C1 40 24 00 00 00 00 00 00",
        ),
    ]
}

#[test]
fn temporal_values_and_points_have_the_bytes_of_neo4j() {
    for (v, bytes) in captured() {
        both_ways(&v, &hex(bytes));
    }
}

/// Two nodes and an edge, as `CREATE (:Person {name: "Ann", a: 1})` made
/// them, and an element that was deleted.
struct Two {
    person: Arc<str>,
    ann: [(Arc<str>, Value); 2],
    since: [(Arc<str>, Value); 1],
}

impl Two {
    fn new() -> Two {
        Two {
            person: Arc::from("Person"),
            ann: [
                (Arc::from("name"), Value::string("Ann")),
                (Arc::from("a"), Value::Int(1)),
            ],
            since: [(Arc::from("since"), Value::Int(1999))],
        }
    }
}

impl Contents for Two {
    fn node(&self, id: u64) -> Option<NodeContent<'_>> {
        (id < 2).then(|| NodeContent {
            labels: std::slice::from_ref(&self.person),
            properties: if id == 0 { &self.ann } else { &[] },
        })
    }

    fn edge(&self, id: u64) -> Option<EdgeContent<'_>> {
        (id == 0).then_some(EdgeContent {
            kind: "KNOWS",
            start: 0,
            end: 1,
            properties: &self.since,
        })
    }
}

/// The element identifier that Neo4j gave, `4:<uuid>:<id>`, as bytes; lpg's
/// is the decimal text of the identifier (TS-07), so a test replaces it.
fn neo4j_id(kind: u8, id: u8) -> String {
    let text = format!("{kind}:1bf3cd65-472a-4118-9382-5ea63c1e3571:{id}");
    let digits: String = text.bytes().map(|b| format!("{b:02X}")).collect();
    format!("D0 28 {digits}")
}

#[test]
fn elements_have_the_structures_of_neo4j() {
    // Neo4j's records, with a, b and r for its element identifiers.
    let ann = "B4 4E 00 91 86 50 65 72 73 6F 6E A2 84 6E 61 6D 65 83 41 6E 6E 81 61 01 {a}";
    let other = "B4 4E 01 91 86 50 65 72 73 6F 6E A0 {b}";
    let knows = "85 4B 4E 4F 57 53 A1 85 73 69 6E 63 65 C9 07 CF {r}";
    let gone = "B4 4E 07 90 A0 {g}";
    let cases = [
        (Value::Node(0), ann.to_owned()),
        (
            Value::Edge(0),
            format!("B8 52 00 00 01 {knows} {{a}} {{b}}"),
        ),
        // The path against the edge: `92 FF 01`.
        (
            Value::Path(Arc::from([1, 0, 0])),
            format!("B3 50 92 {other} {ann} 91 B4 72 00 {knows} 92 FF 01"),
        ),
        (Value::Path(Arc::from([0])), format!("B3 50 91 {ann} 90 90")),
        // Deleted elements: no content, and -1 in the path.
        (Value::Node(7), gone.to_owned()),
        (Value::Edge(7), "B8 52 07 FF FF 80 A0 {g} 80 80".to_owned()),
        (
            Value::Path(Arc::from([0, 7, 7])),
            format!("B3 50 92 {ann} {gone} 91 B4 72 07 80 A0 {{g}} 92 FF 01"),
        ),
    ];
    let two = Two::new();
    for (v, neo4j) in cases {
        let own = [
            ("{a}", "81 30"),
            ("{b}", "81 31"),
            ("{r}", "81 30"),
            ("{g}", "81 37"),
        ]
        .iter()
        .fold(neo4j.clone(), |t, (k, id)| t.replace(k, id));
        let mut out = vec![0xAA];
        value::encode(&mut out, &v, V5, Some(&two), usize::MAX).expect("sent");
        assert_eq!(out[1..], hex(&own), "{v:?}");
        // Neo4j's own bytes are read as the same element.
        let ids = [
            ("{a}", neo4j_id(4, 0)),
            ("{b}", neo4j_id(4, 1)),
            ("{r}", neo4j_id(5, 0)),
            ("{g}", neo4j_id(4, 7)),
        ];
        let sent = ids.iter().fold(neo4j, |t, (k, id)| t.replace(k, id));
        match (&v, decoded(&hex(&sent), V5).expect("an element")) {
            (Value::Node(0), Data::Node(n)) => {
                assert_eq!((n.id, n.labels.len(), n.properties.len()), (0, 1, 2));
                assert_eq!(&*n.element_id, "4:1bf3cd65-472a-4118-9382-5ea63c1e3571:0");
            }
            (Value::Edge(0), Data::Edge(e)) => {
                assert_eq!((e.id, e.start.0, e.end.0, &*e.kind), (0, 0, 1, "KNOWS"));
            }
            (Value::Node(_), Data::Node(n)) => assert!(n.labels.is_empty()),
            (Value::Edge(_), Data::Edge(e)) => assert_eq!((e.start.0, &*e.kind), (-1, "")),
            (Value::Path(p), Data::Path(d)) => {
                assert_eq!(d.steps.len(), p.len() / 2);
                assert!(d.steps.iter().all(|s| *s
                    == PathStep {
                        edge: 0,
                        forward: false,
                        node: 1
                    }));
                if p[..] == [1, 0, 0] {
                    // Against the step: from Ann (0) to the other node (1).
                    assert_eq!((d.edges[0].start.0, d.edges[0].end.0), (0, 1));
                }
            }
            (v, d) => panic!("{v:?} read as {d:?}"),
        }
        // No parameter is a graph element.
        assert!(matches!(encoded(&v, V5), Err(WireError::Unsendable(_))));
        assert!(matches!(
            parameter(&hex(&own), V5),
            Err(WireError::Unsupported(_))
        ));
    }
}

#[test]
fn a_path_lists_each_element_once() {
    // Written by hand from D-SS "Path": nodes [0, 1], edge 0 from 0 to 1,
    // passed forward, back and forward.
    let mut out = Vec::new();
    let path = Value::Path(Arc::from([0, 0, 1, 0, 0, 0, 1]));
    value::encode(&mut out, &path, V5, Some(&Two::new()), usize::MAX).expect("sent");
    assert!(out.ends_with(&hex("96 01 01 FF 00 01 01")), "{out:02X?}");
    let Data::Path(p) = decoded(&out, V5).expect("a path") else {
        panic!("not a path");
    };
    assert_eq!((p.nodes.len(), p.edges.len(), p.steps.len()), (2, 1, 3));
}

#[test]
fn vectors_and_unsupported_types_are_read_from_6_0() {
    let cases = [
        // Neo4j, `VECTOR([1, 2, -3], 3, INT8)` and the other five types.
        (
            "B2 56 CC 01 C8 CC 03 01 02 FD",
            Vector::Int8(vec![1, 2, -3]),
        ),
        (
            "B2 56 CC 01 C9 CC 04 00 01 00 02",
            Vector::Int16(vec![1, 2]),
        ),
        (
            "B2 56 CC 01 CA CC 08 00 00 00 01 00 00 00 02",
            Vector::Int32(vec![1, 2]),
        ),
        (
            "B2 56 CC 01 CB CC 10 00 00 00 00 00 00 00 01 00 00 00 00 00 00 00 02",
            Vector::Int64(vec![1, 2]),
        ),
        (
            "B2 56 CC 01 C6 CC 08 3F C0 00 00 40 00 00 00",
            Vector::Float32(vec![1.5, 2.0]),
        ),
        (
            "B2 56 CC 01 C1 CC 10 3F F8 00 00 00 00 00 00 40 00 00 00 00 00 00 00",
            Vector::Float64(vec![1.5, 2.0]),
        ),
    ];
    for (b, v) in cases {
        let b = hex(b);
        assert_eq!(decoded(&b, V60), Ok(Data::Vector(v)));
        assert_eq!(parameter(&b, V60), Err(WireError::Unsupported("a vector")));
        assert!(matches!(decoded(&b, V5), Err(WireError::Unsupported(_))));
    }
    // Neo4j on 6.0, `RETURN` of a UUID.
    let b = hex("B4 3F 84 55 55 49 44 06 01 A0");
    let Ok(Data::Unsupported(u)) = decoded(&b, V60) else {
        panic!("not an UnsupportedType");
    };
    assert_eq!((&*u.name, u.minimum, u.message), ("UUID", (6, 1), None));
    assert!(matches!(decoded(&b, V5), Err(WireError::Unsupported(_))));
}

#[test]
fn a_zone_name_with_another_offset_is_sent_as_unsupported_or_refused() {
    // FR-BOLT-005: Lisbon has the offset 0 in January, and the record says
    // one hour.
    let ts = "2026-01-01T00:00:00Z".parse().unwrap();
    let kept = ZonedDateTime::stored(ts, "Europe/Lisbon", jiff::tz::offset(1));
    let kept = Value::List(vec![Value::Int(1), Value::ZonedDateTime(Box::new(kept))].into());
    for version in Version::SUPPORTED {
        // No server takes the structure in place of a parameter.
        let mut out = vec![0xAA];
        let refused = value::encode(&mut out, &kept, version, None, usize::MAX);
        assert!(matches!(refused, Err(WireError::Unsendable(_))));
        assert_eq!(out, [0xAA], "nothing is left of the value");
        let sent = value::encode(&mut out, &kept, version, Some(&Two::new()), usize::MAX);
        if version < V60 {
            assert_eq!(out, [0xAA], "nothing is left of the value");
            let e = Error::from(sent.expect_err("refused"));
            assert_eq!((e.code(), e.cause()), ("22N00", None));
        } else {
            sent.expect("sent");
            // D-SS, "UnsupportedType": the head, the name's, then 255, 255.
            assert_eq!(out[1..6], hex("92 01 B4 3F 8E"));
            let Ok(Data::List(l)) = decoded(&out[1..], version) else {
                panic!("not a list");
            };
            let Data::Unsupported(u) = &l[1] else {
                panic!("{l:?}");
            };
            assert_eq!((&*u.name, u.minimum), ("ZONED DATETIME", (255, 255)));
            assert!(u.message.is_some());
        }
    }
}

lpg_test! {
    /// FR-BOLT-005: every value that a version can carry comes back with
    /// the same type and the same bits. A number that none can carry is an
    /// `UnsupportedType` in a row from 6.0, and refused before it and in a
    /// parameter (rmp #592).
    fn random_values_round_trip_on_every_version(ctx) {
        let mut unsupported = [0; 2];
        for _ in 0..ctx.at_least(2_000) {
            let v = values::random_value(ctx.rng(), 0);
            let version = generate::version(ctx.rng());
            let elements = generate::Elements::new(ctx.rng());
            let mut out = Vec::new();
            let sent = value::encode(&mut out, &v, version, Some(&elements), usize::MAX);
            if holds_wide(&v, &elements) {
                unsupported[usize::from(version >= V60)] += 1;
                assert!(!holds_wide(&v, &NONE) || encoded(&v, version).is_err(), "{v:?}");
                if version < V60 {
                    assert!(matches!(sent, Err(WireError::Unsendable(_))), "{v:?}: {sent:?}");
                    continue;
                }
            }
            sent.expect("sent");
            let back = decoded(&out, version).expect("read");
            assert!(same(&v, &back, &elements), "{v:?}\n{back:?}\n{out:02X?}");
            if let Ok(plain) = encoded(&v, version) {
                assert_eq!(plain, out, "no element, so no content");
                assert!(bit_eq(&parameter(&out, version).expect("read"), &v));
            }
        }
        assert!(unsupported.iter().all(|&n| n > 0), "{unsupported:?}");
    }
}

/// The contents of elements that are all deleted.
const NONE: Deleted = Deleted;

struct Deleted;

impl Contents for Deleted {
    fn node(&self, _: u64) -> Option<NodeContent<'_>> {
        None
    }

    fn edge(&self, _: u64) -> Option<EdgeContent<'_>> {
        None
    }
}

/// Whether `v`, or an element of `c` that it names, holds a number outside
/// INT64 and FLOAT64.
fn holds_wide(v: &Value, c: &dyn Contents) -> bool {
    let wide = |p: &[(Arc<str>, Value)]| p.iter().any(|(_, v)| holds_wide(v, c));
    let node = |id: u64| c.node(id).is_some_and(|n| wide(n.properties));
    let edge = |id: u64| c.edge(id).is_some_and(|e| wide(e.properties));
    match v {
        Value::Numeric(_) => true,
        Value::Node(id) => node(*id),
        Value::Edge(id) => edge(*id),
        Value::Path(p) => {
            (p.iter().enumerate()).any(|(i, &id)| if i % 2 == 0 { node(id) } else { edge(id) })
        }
        Value::List(l) => l.iter().any(|v| holds_wide(v, c)),
        Value::Record(r) => wide(r),
        _ => false,
    }
}

/// Whether `d` is `v` with the contents of its elements.
fn same(v: &Value, d: &Data, e: &generate::Elements) -> bool {
    fn fields(r: &[(Arc<str>, Value)], d: &[(Arc<str>, Data)], e: &generate::Elements) -> bool {
        r.len() == d.len()
            && r.iter()
                .zip(d)
                .all(|((n, v), (m, d))| n == m && same(v, d, e))
    }
    let node = |id: u64, n: &value::Node| {
        let c = e.node(id);
        n.id == id as i64
            && *n.element_id == *id.to_string()
            && n.labels == c.map_or(&[][..], |c| c.labels)
            && fields(c.map_or(&[], |c| c.properties), &n.properties, e)
    };
    let edge = |id: u64, d: &value::Edge| {
        let c = e.edge(id);
        d.id == id as i64
            && *d.element_id == *id.to_string()
            && *d.kind == *c.map_or("", |c| c.kind)
            && fields(c.map_or(&[], |c| c.properties), &d.properties, e)
    };
    match (v, d) {
        (Value::Node(id), Data::Node(n)) => node(*id, n),
        (Value::Edge(id), Data::Edge(d)) => {
            let ends = e.edge(*id).map(|c| (c.start, c.end));
            edge(*id, d)
                && (d.start.0, d.end.0) == ends.map_or((-1, -1), |e| (e.0 as i64, e.1 as i64))
                && *d.start.1 == *ends.map_or(String::new(), |e| e.0.to_string())
                && *d.end.1 == *ends.map_or(String::new(), |e| e.1.to_string())
        }
        (Value::Path(p), Data::Path(d)) => {
            node(p[0], &d.nodes[0])
                && d.steps.len() == p.len() / 2
                && p.windows(3).step_by(2).zip(&d.steps).all(|(w, s)| {
                    let forward = e.edge(w[1]).is_some_and(|c| c.start == w[0]);
                    edge(w[1], &d.edges[s.edge])
                        && node(w[2], &d.nodes[s.node])
                        && s.forward == forward
                })
        }
        (Value::List(l), Data::List(d)) => {
            l.len() == d.len() && l.iter().zip(d).all(|(v, d)| same(v, d, e))
        }
        (Value::Record(r), Data::Map(d)) => fields(r, d, e),
        (Value::Numeric(n), Data::Unsupported(u)) => {
            let name = match () {
                () if n.is_integer() => "INTEGER",
                () if n.is_float() => "FLOAT",
                () => "DECIMAL",
            };
            *u.name == *name && u.minimum == (255, 255) && u.message.is_some()
        }
        (v, Data::Value(d)) => bit_eq(v, d),
        _ => false,
    }
}

lpg_test! {
    /// What a server may send, in any form of its sizes and integers, is
    /// read as it was meant: the bytes are the generator's, not lpg's.
    fn random_packstream_is_read_as_written(ctx) {
        for _ in 0..ctx.at_least(1_000) {
            let version = generate::version(ctx.rng());
            let mut bytes = Vec::new();
            let sent = generate::sent(ctx.rng(), &mut bytes, version, 3);
            assert_eq!(decoded(&bytes, version).as_ref(), Ok(&sent), "{bytes:02X?}");
        }
    }
}

lpg_test! {
    /// A damaged message is an error or another value, never a panic, and
    /// the decoded value keeps to the limits.
    fn damaged_messages_never_panic(ctx) {
        for _ in 0..ctx.at_least(3_000) {
            let version = generate::version(ctx.rng());
            let mut bytes = Vec::new();
            generate::sent(ctx.rng(), &mut bytes, version, 3);
            for _ in 0..ctx.next_in(1..4) {
                if !bytes.is_empty() {
                    generate::damage(ctx.rng(), &mut bytes);
                }
            }
            let _ = decoded(&bytes, version);
            if let Ok(v) = parameter(&bytes, version) {
                limits::enter(&v, limits::MAX_BYTES).expect("within the limits");
            }
        }
    }
}

// ---- Hostile input ----

#[test]
fn malformed_values_are_refused() {
    let hour = "CB 00 00 03 46 30 B8 A0 00"; // 3 600 000 000 000
    let cases: [(&str, &str); 29] = [
        ("", "08N06>22G03"),
        // Go driver, lines 714 to 718: cut short, and sizes over the input.
        ("D0 03 61 62", "08N06>22G03"),
        ("CC 03 01 02", "08N06>22G03"),
        ("D2 FF FF FF FF 61", "08N06>22N56"),
        ("CE FF FF FF FF 01", "08N06>22N56"),
        ("D2 7F FF FF FF 61", "08N06>22G03"),
        ("D6 7F FF FF FF 01", "08N06>22G03"),
        ("DA 7F FF FF FF 01", "08N06>22G03"),
        ("92 01", "08N06>22G03"),
        // Text that is not UTF-8, a key that is not a string, a key twice.
        ("82 C3 28", "08N06>22G03"),
        ("A1 01 01", "08N06>22G03>22N01"),
        ("A2 81 61 01 81 61 02", "08N06>22N54"),
        // Bytes after the value.
        ("01 02", "08N06>22G03"),
        // Structures: an unknown tag, the date-time of Bolt 4, the wrong
        // number and types of fields.
        ("B1 01 01", "08N06>22N00>22N97"),
        ("B3 46 00 00 00", "08N06>22N00>22N97"),
        ("B2 44 00 00", "08N06>08N11>22N57"),
        ("B1 44 C1 00 00 00 00 00 00 00 00", "08N06>22G03>22N01"),
        ("B3 58 C9 1C 23 01 02", "08N06>22G03>22N01"),
        // Outside the range of the type: a date, a time, an offset, a zone,
        // a duration, an SRID.
        ("B1 44 CB 7F FF FF FF FF FF FF FF", "08N06>22N11"),
        ("B1 74 FF", "22007>22N11"),
        ("B2 54 00 CA 00 01 86 A0", "08N06>08N06>22N15"),
        ("B3 69 00 00 85 4D 61 72 73 21", "08N06>08N06>22NB5"),
        // The zones `localtime` and `posixrules` of the host (rmp #519).
        (
            "B3 69 00 00 89 6C 6F 63 61 6C 74 69 6D 65",
            "08N06>08N06>22NB5",
        ),
        (
            "B3 69 00 00 8A 70 6F 73 69 78 72 75 6C 65 73",
            "08N06>08N06>22NB5",
        ),
        ("B4 45 CB 7F FF FF FF FF FF FF FF 00 00 00", "22015>22N28"),
        (
            "B3 58 01 C1 00 00 00 00 00 00 00 00 C1 00 00 00 00 00 00 00 00",
            "08N06>08N06>22000>22N21",
        ),
        // Coordinates that make no point: two in a system of three, one
        // that is not a number, a latitude of 91.
        (
            "B3 58 C9 23 C5 C1 00 00 00 00 00 00 00 00 C1 00 00 00 00 00 00 00 00",
            "08N06>08N06>22N24>22N20",
        ),
        (
            "B3 58 C9 1C 23 C1 7F F8 00 00 00 00 00 00 C1 00 00 00 00 00 00 00 00",
            "08N06>08N06>22N24>22000>22N24",
        ),
        (
            "B3 58 C9 10 E6 C1 00 00 00 00 00 00 00 00 C1 40 56 C0 00 00 00 00 00",
            "08N06>08N06>22N24>22000>22N23",
        ),
    ];
    for (bytes, codes) in cases {
        for v in [V5, V61] {
            let e = parameter(&hex(bytes), v).expect_err(bytes);
            let e = Error::from(e);
            let chain = std::iter::successors(Some(&e), |e| e.cause()).map(Error::code);
            assert_eq!(chain.collect::<Vec<_>>().join(">"), codes, "{bytes}");
        }
    }
    assert!(parameter(&hex(&format!("B1 74 {hour}")), V5).is_ok());
    // A zone is written with its own name: another case is another text.
    let lower = "B3 69 00 00 8C 65 75 72 6F 70 65 2F 70 61 72 69 73";
    assert!(matches!(
        parameter(&hex(lower), V5),
        Err(WireError::Range(_))
    ));
    // Paths with an index of nothing: no node, an odd list, edge 0, edge 1
    // of none, node 1 of one.
    let node = "B4 4E 00 90 A0 81 30";
    let edge = "B4 72 00 81 52 A0 81 30";
    for (nodes, edges, indices) in [
        ("90".to_owned(), "90".to_owned(), "90"),
        (format!("91 {node}"), "90".to_owned(), "91 01"),
        (format!("91 {node}"), format!("91 {edge}"), "92 00 00"),
        (format!("91 {node}"), "90".to_owned(), "92 01 00"),
        (format!("91 {node}"), format!("91 {edge}"), "92 01 01"),
        (format!("91 {node}"), format!("91 {edge}"), "92 01 FF"),
        (
            format!("91 {node}"),
            format!("91 {edge}"),
            "92 CB 80 00 00 00 00 00 00 00 00",
        ),
    ] {
        let bytes = hex(&format!("B3 50 {nodes} {edges} {indices}"));
        assert!(matches!(decoded(&bytes, V5), Err(WireError::Malformed(_))));
    }
}

#[test]
fn nanoseconds_outside_a_second_are_carried() {
    // As Neo4j read them (rmp #509): -1 ns and 2 500 000 000 ns.
    let at = |b: &str| parameter(&hex(b), V5).expect("a value");
    assert!(bit_eq(
        &at("B3 49 00 FF 00"),
        &values::offset_zoned("1969-12-31T23:59:59.999999999", 0)
    ));
    assert!(bit_eq(
        &at("B2 64 00 CB 00 00 00 00 95 02 F9 00"),
        &Value::LocalDateTime("1970-01-01T00:00:02.5".parse().unwrap())
    ));
}

#[test]
fn a_value_nests_at_most_256_levels() {
    let nested = |n: usize| [vec![0x91; n], vec![0x01]].concat();
    let v = parameter(&nested(limits::MAX_DEPTH), V5).expect("the deepest value");
    assert_eq!(encoded(&v, V5).expect("sent"), nested(limits::MAX_DEPTH));
    for n in [limits::MAX_DEPTH + 1, 1_000_000] {
        assert!(matches!(
            parameter(&nested(n), V5),
            Err(WireError::Limit(_))
        ));
    }
    // A node inside the properties of a node, on and on: `B4 4E 00 90 A1 80`.
    let nodes = hex("B4 4E 00 90 A1 80").repeat(100_000);
    assert!(matches!(decoded(&nodes, V5), Err(WireError::Limit(_))));
}

#[test]
fn the_limits_before_authentication_are_those_of_neo4j() {
    let read = |body: &str| {
        let bytes = hex(&format!("B1 01 {body}"));
        let mut r = Reader::new(&bytes, V5, Limits::UNAUTHENTICATED);
        assert_eq!(r.message(), Ok((0x01, 1)));
        r.data().map(drop)
    };
    // The probes: a dictionary with a list of 50 elements, or of 70, and
    // one and two lists inside a list.
    let list = |n: usize| format!("A1 81 61 D4 {n:02X} {}", "01".repeat(n));
    assert_eq!(read(&list(50)), Ok(()));
    assert_eq!(read(&list(64)), Ok(()));
    assert!(matches!(read(&list(65)), Err(WireError::Limit(_))));
    assert_eq!(read("A1 81 61 91 91 01"), Ok(()));
    assert!(matches!(
        read("A1 81 61 91 91 91 01"),
        Err(WireError::Limit(_))
    ));
}

#[test]
fn memory_is_bounded_before_it_is_allocated() {
    // The message is 40 MiB of nulls: 24 bytes each once decoded.
    let n = 40usize << 20;
    let mut bytes = vec![0xD6];
    bytes.extend((n as u32).to_be_bytes());
    bytes.resize(5 + n, 0xC0);
    let limits = Limits {
        decoded: 64 << 20,
        ..Limits::AUTHENTICATED
    };
    let info = allocation_counter::measure(|| {
        let mut r = Reader::new(&bytes, V5, limits);
        assert!(matches!(r.data(), Err(WireError::Limit(_))));
    });
    assert_eq!(info.bytes_max, 0, "refused at its head");
    // An announced size allocates nothing.
    let huge = [&[0xD6u8, 0x7F, 0xFF, 0xFF, 0xFF][..], &[0xC0; 100]].concat();
    let info = allocation_counter::measure(|| {
        assert!(decoded(&huge, V5).is_err());
        let mut d = Dechunker::new(usize::MAX);
        d.advance(&[0xFF, 0xFF, 1]).expect("part of a chunk");
    });
    assert!(info.bytes_max < 256, "{} bytes", info.bytes_max);
}

/// The least [`Limits::decoded`] with which `bytes` is read: the most that
/// its reading counts at any time.
fn counted(bytes: &[u8], version: Version) -> u64 {
    let reads = |decoded| {
        let limits = Limits {
            decoded,
            ..Limits::AUTHENTICATED
        };
        Reader::new(bytes, version, limits).data().is_ok()
    };
    let (mut low, mut high) = (0, limits::MAX_BYTES);
    assert!(reads(high));
    while low < high {
        let middle = low.midpoint(high);
        if reads(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

#[test]
fn decoding_takes_no_more_memory_than_it_counts() {
    // Elements of few bytes that are many once decoded.
    let elements = [
        "01",                                                     // an integer
        "90",                                                     // an empty list
        "A0",                                                     // an empty dictionary
        "80",                                                     // an empty string
        "CC 00",                                                  // an empty byte string
        "81 41",                                                  // a string of one byte
        "91 01",                                                  // a list of one integer
        "A1 80 01",                                               // a dictionary of one entry
        "B3 49 00 00 00",                                         // a date-time
        "B3 69 00 00 83 55 54 43",                                // a date-time of a zone
        "B4 45 00 00 00 00",                                      // a duration
        "B3 58 C9 1C 23 C1 0000000000000000 C1 0000000000000000", // a point
        "E0 00000000000000000000000000000000",                    // a UUID
        "B2 56 CC 01 C8 CC 01 00",                                // a vector
        "B4 4E 00 90 A0 80",                                      // a node
        "B8 52 00 00 00 80 A0 80 80 80",                          // a relationship
        "B3 50 91 B4 4E 00 90 A0 80 90 90",                       // a path
        "B4 3F 80 00 00 A0",                                      // an UnsupportedType
    ];
    let n = 5000usize;
    // Many in one list, as values of one dictionary, and after an element
    // that is not a `Value`, which turns the list into a `Data::List`.
    let head = |marker: u8, n: usize| [&[marker][..], &(n as u32).to_be_bytes()].concat();
    let uuid = hex("E0 00000000000000000000000000000000");
    for e in elements {
        let one = hex(e);
        let list = [head(0xD6, n), one.repeat(n)].concat();
        let entries = (0..n).flat_map(|i| [&[0x85], format!("{i:05}").as_bytes(), &one].concat());
        let map = [head(0xDA, n), entries.collect()].concat();
        let late = [head(0xD6, n + 1), one.repeat(n), uuid.clone()].concat();
        for bytes in [list, map, late] {
            // The zone is read from the system's files once.
            let read = decoded(&bytes, V61).expect("read");
            let mut back = None;
            let info = allocation_counter::measure(|| back = decoded(&bytes, V61).ok());
            let counted = counted(&bytes, V61);
            assert_eq!(back.as_ref(), Some(&read));
            assert!(
                info.bytes_max <= counted,
                "{e}: {} over {counted}",
                info.bytes_max
            );
            // And not many times more than the value takes.
            assert!(
                counted < 4 * info.bytes_max,
                "{e}: {counted} for {}",
                info.bytes_max
            );
            if let Data::Value(v) = read {
                let size = limits::measure(&v, u64::MAX).expect("in the limits");
                assert!(size <= counted, "{e}: a value of {size} over {counted}");
            }
        }
    }
}

lpg_test! {
    /// A value that is read keeps to the limit of its reading, so the engine
    /// does not refuse for its size what the endpoint accepted.
    fn a_random_value_is_counted_at_least_as_the_engine_does(ctx) {
        for _ in 0..ctx.at_least(500) {
            let v = values::random_value(ctx.rng(), 0);
            let version = generate::version(ctx.rng());
            let mut read = Vec::new();
            if let Ok(bytes) = encoded(&v, version) {
                read.push((v, bytes));
            }
            let mut bytes = Vec::new();
            if let Data::Value(v) = generate::sent(ctx.rng(), &mut bytes, version, 3) {
                read.push((v, bytes));
            }
            for (v, bytes) in read {
                let size = limits::measure(&v, u64::MAX).expect("in the limits");
                assert!(size <= counted(&bytes, version), "{size}: {v:?}");
            }
        }
    }
}

#[test]
fn nested_lists_reserve_only_what_arrives() {
    // 255 lists, each of which announces every byte that is left, and then
    // a reserved marker.
    let size = 200_000u32;
    let mut bytes = Vec::new();
    for _ in 0..255 {
        bytes.push(0xD6);
        bytes.extend((size - 5 * 255).to_be_bytes());
    }
    bytes.push(0xC4);
    bytes.resize(size as usize, 0xC0);
    let limits = Limits {
        decoded: u64::MAX,
        ..Limits::AUTHENTICATED
    };
    let info = allocation_counter::measure(|| {
        let mut r = Reader::new(&bytes, V5, limits);
        assert_eq!(r.data(), Err(WireError::Type("a reserved marker")));
    });
    assert!(info.bytes_max < 8 << 20, "{} bytes", info.bytes_max);
}

/// One node with a property of `size` bytes, whatever the identifier.
struct Large([(Arc<str>, Value); 1]);

impl Large {
    fn new(size: usize) -> Large {
        Large([(Arc::from("p"), Value::Bytes(vec![7; size].into()))])
    }
}

impl Contents for Large {
    fn node(&self, _: u64) -> Option<NodeContent<'_>> {
        Some(NodeContent {
            labels: &[],
            properties: &self.0,
        })
    }

    fn edge(&self, _: u64) -> Option<EdgeContent<'_>> {
        Some(EdgeContent {
            kind: "T",
            start: 0,
            end: 0,
            properties: &self.0,
        })
    }
}

#[test]
fn a_value_that_grows_when_it_is_sent_stops_at_the_limit() {
    let large = Large::new(1 << 20);
    let max = 4usize << 20;
    let string = Value::String("a".repeat(1 << 20).into());
    let field = |i: usize| {
        (
            Arc::from(format!("{i:03}{}", "k".repeat(1 << 20))),
            Value::Null,
        )
    };
    let shared = Value::List(vec![string; 500].into());
    for v in [
        Value::List(vec![Value::Node(0); 500].into()),
        Value::List(vec![Value::Edge(0); 500].into()),
        Value::Path((0..501).collect()),
        shared.clone(),
        Value::List(vec![shared; 500].into()),
        Value::Record((0..8).map(field).collect()),
        Value::List(vec![Value::Null; max + 1].into()),
        Value::Bytes(vec![7; max].into()),
    ] {
        let mut out = vec![0xAA];
        let mut sent = Ok(());
        let info = allocation_counter::measure(|| {
            sent = value::encode(&mut out, &v, V5, Some(&large), max);
        });
        assert_eq!((sent, out.len()), (Err(WireError::TooLarge), 1));
        // The buffer doubles, and the old one is copied: 2 + 1 times.
        assert!(
            info.bytes_max < 3 * max as u64 + 100_000,
            "{}",
            info.bytes_max
        );
    }
    // The error is one of the result, not of the protocol.
    let e = Error::from(WireError::TooLarge);
    assert_eq!((e.code(), e.cause()), ("22N56", None));
}

lpg_test! {
    /// The limit is exact: a value is sent if and only if it fits, and what
    /// was in the buffer stays.
    fn a_value_is_sent_if_and_only_if_it_fits(ctx) {
        for _ in 0..ctx.at_least(1_000) {
            let v = values::random_value(ctx.rng(), 0);
            let version = generate::version(ctx.rng());
            let elements = generate::Elements::new(ctx.rng());
            let mut whole = vec![0xAA];
            let sent = value::encode(&mut whole, &v, version, Some(&elements), usize::MAX);
            if version < V60 && holds_wide(&v, &elements) {
                assert!(matches!(sent, Err(WireError::Unsendable(_))), "{v:?}: {sent:?}");
                assert_eq!(whole, [0xAA], "nothing is left of the value");
                continue;
            }
            sent.expect("sent");
            let size = whole.len() - 1;
            let max = ctx.next_in(0..size + 3);
            let mut out = vec![0xAA];
            let sent = value::encode(&mut out, &v, version, Some(&elements), max);
            if size <= max {
                assert_eq!((sent, &out), (Ok(()), &whole));
            } else {
                assert_eq!((sent, &out[..]), (Err(WireError::TooLarge), &[0xAA][..]), "{v:?}");
            }
        }
    }
}

#[test]
fn debug_shows_no_byte_of_a_message() {
    let secret = "correct horse";
    let mut message = Vec::new();
    ps::string(&mut message, secret).expect("short");
    let mut framed = Vec::new();
    frame(&message, &mut framed);
    let mut d = Dechunker::new(1000);
    d.advance(&framed).expect("a message");
    let mut r = Reader::new(&message, V5, Limits::UNAUTHENTICATED);
    let mut shown = format!("{d:?} {r:?} {:?}", Item::Bytes(secret.as_bytes()));
    shown += &format!("{:?} {:?}", r.item(), Item::Int(987_654_321));
    // As text, and as the numbers of its first bytes.
    for hidden in [secret, "99, 111", "63, 6f", "987654321"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    assert!(
        shown.contains("String(13 bytes)") && shown.contains("14 bytes"),
        "{shown}"
    );
}

// ---- Framing ----

#[test]
fn a_released_message_holds_no_memory() {
    let mut framed = Vec::new();
    frame(&vec![7; 64 << 20], &mut framed);
    let mut d = Dechunker::new(usize::MAX);
    let info = allocation_counter::measure(|| {
        assert_eq!(d.advance(&framed), Ok((framed.len(), true)));
        assert_eq!(d.message().len(), 64 << 20);
        d.release();
        assert!(d.message().is_empty());
    });
    assert!(
        info.bytes_current <= 1 << 16,
        "{} bytes",
        info.bytes_current
    );
    // The next message is read as usual, and one that is not whole stays.
    assert_eq!(d.advance(&[0, 2, 1]), Ok((3, false)));
    d.release();
    assert_eq!(d.advance(&[2, 0, 0]), Ok((3, true)));
    assert_eq!(d.message(), [1, 2]);
}

/// The messages in `bytes`, given in pieces of random sizes.
fn messages(rng: &mut ChaCha8Rng, d: &mut Dechunker, bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let most = [1, 5, 70_000][rng.random_range(0..3)];
        let n = rng.random_range(1..=rest.len().min(most));
        let mut piece = &rest[..n];
        rest = &rest[n..];
        while !piece.is_empty() {
            let (used, whole) = d.advance(piece).expect("under the limit");
            assert!(whole || used == piece.len());
            if whole {
                out.push(d.message().to_vec());
            }
            piece = &piece[used..];
        }
    }
    out
}

lpg_test! {
    /// D-BOLTMSG, "Examples of how Bolt chunks messages".
    fn messages_have_the_documented_chunks(ctx) {
        let one = "00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F";
        let two = "0F 0E 0D 0C 0B 0A 09 08";
        let mut out = Vec::new();
        frame(&hex(one), &mut out);
        assert_eq!(out, hex(&format!("00 10 {one} 00 00")));
        no_op(&mut out);
        frame(&hex(two), &mut out);
        let with_no_op = hex(&format!("00 10 {one} 00 00 00 00 00 08 {two} 00 00"));
        assert_eq!(out, with_no_op);
        let mut d = Dechunker::new(1000);
        let split = hex(&format!("00 10 {one} 00 04 01 02 03 04 00 00"));
        assert_eq!(messages(ctx.rng(), &mut d, &split), [hex(&format!("{one} 01 02 03 04"))]);
        assert_eq!(messages(ctx.rng(), &mut d, &with_no_op), [hex(one), hex(two)]);
    }
}

lpg_test! {
    /// Any division into chunks, and any pieces of the stream, give the
    /// same messages; what lpg frames is among them.
    fn messages_survive_any_division(ctx) {
        for _ in 0..ctx.at_least(100) {
            let sent: Vec<Vec<u8>> = (0..ctx.next_in(1..5usize))
                .map(|_| {
                    let n = [1, 100, MAX_CHUNK, MAX_CHUNK + 1, 200_000][ctx.next_in(0..5usize)];
                    let n = ctx.next_in(1..=n);
                    (0..n).map(|_| ctx.rng().random()).collect()
                })
                .collect();
            let (mut divided, mut framed) = (Vec::new(), Vec::new());
            for m in &sent {
                generate::chunks(ctx.rng(), m, &mut divided);
                frame(m, &mut framed);
            }
            let mut d = Dechunker::new(200_000);
            assert!(messages(ctx.rng(), &mut d, &divided) == sent);
            assert!(messages(ctx.rng(), &mut d, &framed) == sent);
        }
    }
}

#[test]
fn a_message_over_the_limit_is_refused_at_its_chunk() {
    // Neo4j's limit before authentication: 8192 bytes pass and 8193 do not.
    let limit = Limits::UNAUTHENTICATED.message;
    let mut framed = Vec::new();
    frame(&vec![7; limit], &mut framed);
    let mut d = Dechunker::new(limit);
    assert_eq!(d.advance(&framed), Ok((framed.len(), true)));
    // Refused at the length of the chunk that passes the limit.
    let over = [&hex("00 02 01 02 20 00")[..], &[7; 10]].concat();
    assert!(d.advance(&over).is_err());
    assert!(
        d.advance(&[0, 0]).is_err(),
        "the stream has no next message"
    );
    // After authentication the limit is another one.
    let mut d = Dechunker::new(limit);
    d.set_limit(limit + 2);
    assert_eq!(d.advance(&over[..6]), Ok((6, false)));
}

// ---- Handshake ----

/// The server's answer to four proposals and what it decided.
fn propose(proposals: &str) -> (String, Step) {
    let input = [&MAGIC[..], &hex(proposals)].concat();
    assert_eq!(input.len(), 20, "{proposals}");
    let mut out = Vec::new();
    let step = Server::default().advance(&input, &mut out);
    (out.iter().map(|b| format!("{b:02X}")).collect(), step)
}

const Z: &str = "00000000";

#[test]
fn the_server_negotiates_what_neo4j_does_from_5_0() {
    // Every version alone. Neo4j answers 4.4 too, which TS-22 refuses.
    for major in 0..=7u8 {
        for minor in 0..=9u8 {
            let (answer, step) = propose(&format!("0000{minor:02X}{major:02X}{Z}{Z}{Z}"));
            let v = Version::new(major, minor);
            let supported = matches!((major, minor), (5, 0..=4 | 6..=8) | (6, 0 | 1));
            assert_eq!(Version::SUPPORTED.contains(&v), supported);
            if supported {
                assert_eq!(answer, format!("0000{minor:02X}{major:02X}"));
                assert_eq!(step, Step::Agreed(20, v));
            } else {
                assert_eq!((&*answer, step), (Z, Step::Refused), "{major}.{minor}");
            }
        }
    }
    // Neo4j's answers to ranges, orders and unknown manifests.
    for (proposals, answer) in [
        (format!("00080805{Z}{Z}{Z}"), "00000805"),
        (format!("00050505{Z}{Z}{Z}"), "00000405"),
        (format!("00090905{Z}{Z}{Z}"), "00000805"),
        (format!("00010106{Z}{Z}{Z}"), "00000106"),
        (format!("7F000805{Z}{Z}{Z}"), "00000805"),
        (format!("0000000500000805{Z}{Z}"), "00000005"),
        (format!("00000805000001FF{Z}{Z}"), "00000805"),
        (format!("000002FF00000805{Z}{Z}"), "00000805"),
        (format!("{Z}{Z}{Z}00000006"), "00000006"),
        (format!("000000040000000500000004{Z}"), "00000005"),
        (format!("00000404{Z}{Z}{Z}"), Z),
        (format!("{Z}{Z}{Z}{Z}"), Z),
    ] {
        assert_eq!(propose(&proposals).0, answer, "{proposals}");
    }
    // Closed without an answer: a range below minor version 0, other magic.
    let closed = (String::new(), Step::Refused);
    assert_eq!(propose(&format!("00090205{Z}{Z}{Z}")), closed);
    assert_eq!(propose(&format!("00000805{Z}{Z}00090205")), closed);
    let mut out = Vec::new();
    assert_eq!(Server::default().advance(b"GET ", &mut out), Step::Refused);
    assert!(out.is_empty());
}

#[test]
fn the_server_offers_its_manifest() {
    // Neo4j's manifest, `04 00040404 00040405 00020805 00010106 00`,
    // without its range of 4.x.
    let manifest = "000001FF03000404050002080500010106".to_owned() + "00";
    for proposals in [
        format!("000001FF{Z}{Z}{Z}"),
        format!("000102FF00000805{Z}{Z}"),
    ] {
        assert_eq!(propose(&proposals), (manifest.clone(), Step::More(20)));
    }
    let choose = |bytes: &str| {
        let mut s = Server::default();
        let mut out = Vec::new();
        let first = [&MAGIC[..], &hex("000001FF"), &[0; 12]].concat();
        assert_eq!(s.advance(&first, &mut out), Step::More(20));
        out.clear();
        let step = s.advance(&hex(bytes), &mut out);
        assert!(out.is_empty(), "nothing is answered to a choice");
        step
    };
    for v in Version::SUPPORTED {
        let bytes = format!("0000{:02X}{:02X}00", v.minor, v.major);
        assert_eq!(choose(&bytes), Step::Agreed(5, v));
    }
    // The bytes after the choice are the first message's.
    assert_eq!(choose("0000080500 0010"), Step::Agreed(5, V5));
    assert_eq!(choose("0000080580 00"), Step::Agreed(6, V5));
    for incomplete in ["", "0000", "00000805", "0000080580"] {
        assert_eq!(choose(incomplete), Step::More(0), "{incomplete}");
    }
    // As on Neo4j: 5.5, 6.2, zero, a range, a capability; and 4.4, a
    // number that does not end.
    for refused in [
        "0000050500",
        "0000020600",
        "0000000000",
        "0002080500",
        "0000080501",
        "0000040400",
        "00000805 FFFFFFFFFFFFFFFFFFFF01",
    ] {
        assert_eq!(choose(refused), Step::Refused, "{refused}");
    }
}

/// What a client that proposed its versions does with the server's bytes.
fn client(answer: &str) -> (Vec<u8>, Step) {
    let (mut sent, mut out) = (Vec::new(), Vec::new());
    let mut c = Client::start(&mut sent);
    assert_eq!(sent, hex("6060B017 000001FF 00010106 00020805 00040405"));
    let step = c.advance(&hex(answer), &mut out);
    (out, step)
}

#[test]
fn the_client_takes_the_best_version() {
    // Neo4j 2026.09.0's manifest; then D-HS's example of a server with 5.8
    // to 5.6, 4.4 to 4.0 and capabilities, from which D-HS's client, which
    // knows 5.7, takes 5.7, and lpg 5.8.
    for (manifest, choice, len, v) in [
        (
            "000001FF 04 00040404 00040405 00020805 00010106 00",
            "00000106 00",
            22,
            V61,
        ),
        ("000001FF 02 00020805 00040404 09", "00000805 00", 14, V5),
        ("000001FF 01 00090905 00", "00000805 00", 10, V5),
    ] {
        assert_eq!(client(manifest), (hex(choice), Step::Agreed(len, v)));
        for cut in 0..len {
            let text: String = manifest.split_whitespace().collect();
            assert_eq!(client(&text[..2 * cut]), (Vec::new(), Step::More(0)));
        }
    }
    for v in Version::SUPPORTED {
        let answer = format!("0000{:02X}{:02X}", v.minor, v.major);
        assert_eq!(client(&answer), (Vec::new(), Step::Agreed(4, v)));
    }
    // No common version: the Go driver answers zero and no capabilities
    // (`internal/bolt/connect.go`).
    for manifest in [
        "000001FF 01 00040404 00",
        "000001FF 01 00000505 00",
        "000001FF 00 00",
    ] {
        assert_eq!(client(manifest), (hex("0000000000"), Step::Refused));
    }
    // Zero, 4.4, 5.5, a range, HTTP; too many entries, a malformed range.
    for answer in [
        "00000000",
        "00000404",
        "00000505",
        "00010805",
        "48545450",
        "000001FF 8102",
        "000001FF 01 00090805 00",
    ] {
        assert_eq!(client(answer), (Vec::new(), Step::Refused), "{answer}");
    }
}

#[test]
fn numbers_are_read_as_documented() {
    // D-HS, "VarInt": 1, 127 and 1 851 775; the last is too many entries.
    let entries = "00000404".repeat(127);
    let (_, step) = client(&format!("000001FF 7F {entries} FF8271"));
    assert_eq!(step, Step::Refused);
    let (out, step) = client("000001FF 01 00000805 FF8271");
    assert_eq!((out, step), (hex("0000080500"), Step::Agreed(12, V5)));
    assert_eq!(client("000001FF FF8271").1, Step::Refused);
}

#[test]
fn a_client_and_a_server_agree_on_6_1() {
    let (mut to_server, mut to_client) = (Vec::new(), Vec::new());
    let mut c = Client::start(&mut to_server);
    let mut s = Server::default();
    assert_eq!(s.advance(&to_server, &mut to_client), Step::More(20));
    to_server.clear();
    let Step::Agreed(_, chosen) = c.advance(&to_client, &mut to_server) else {
        panic!("no version");
    };
    assert_eq!(s.advance(&to_server, &mut to_client), Step::Agreed(5, V61));
    assert_eq!(chosen, V61);
}

lpg_test! {
    /// Any four proposals: the server's answer does not depend on the
    /// pieces the bytes arrive in, and is a version of the first proposal
    /// that holds one, or none.
    fn random_proposals_get_the_first_supported_version(ctx) {
        for _ in 0..ctx.at_least(2_000) {
            let mut input = MAGIC.to_vec();
            let mut expected = None;
            for _ in 0..4 {
                let minor = ctx.next_in(0..10u8);
                let (range, major) = (ctx.next_in(0..=minor), ctx.next_in(3..8u8));
                input.extend([ctx.rng().random(), range, minor, major]);
                expected = expected.or_else(|| {
                    (minor - range..=minor)
                        .rev()
                        .map(|m| Version::new(major, m))
                        .find(|v| Version::SUPPORTED.contains(v))
                });
            }
            let (mut s, mut out) = (Server::default(), Vec::new());
            for cut in 0..20 {
                assert_eq!(s.advance(&input[..cut], &mut out), Step::More(0));
            }
            let step = s.advance(&input, &mut out);
            match expected {
                Some(v) => {
                    assert_eq!(step, Step::Agreed(20, v));
                    assert_eq!(out, [0, 0, v.minor, v.major]);
                }
                None => assert_eq!((step, &out[..]), (Step::Refused, &[0; 4][..])),
            }
        }
    }
}

#[test]
fn a_null_item_is_not_a_message() {
    let mut r = Reader::new(&[0xC0], V5, Limits::AUTHENTICATED);
    assert!(matches!(r.message(), Err(WireError::Malformed(_))));
    let mut r = Reader::new(&[0xC0], V5, Limits::AUTHENTICATED);
    assert_eq!(r.item(), Ok(Item::Null));
}

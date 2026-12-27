//! Data that leaves lpg and comes back (rmp #592): what [`super::values`]
//! does not send. That suite takes each scalar value and each name through
//! every way out; this one takes
//!
//! * graphs of a closed type whose properties have every declared type, with
//!   key and implied labels, undirected edges, loops and delimited names, and
//!   the same elements in an open graph, with nodes without a label;
//! * lists and records with nulls, nested, whose fields have any name.
//!
//! Values are compared by type and bits ([`bit_eq`]), never by `=`. What a way
//! cannot carry it must refuse.

use std::collections::BTreeMap;
use std::path::Path;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use rand::RngExt;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;

use super::values::{Wrong, edge_values, new_database, quote, rows, short};
use crate::obs::names::store_size::SPILL_BYTES;
use crate::obs::recording::RecordingSink;
use crate::ops::bulk::export::{each_edge, each_node};
use crate::ops::bulk::import::graph_at;
use crate::ops::bulk::jsonl::from_json;
use crate::ops::bulk::tests::{Content, assert_same_in, content, ends, report_lines, request};
use crate::ops::bulk::{ExportScope, Format, ImportMode, ImportRequest, ImportTarget, OnInvalid};
use crate::ops::migrate::migrate_with;
use crate::ops::migrate::tests::{TEST_FORMATS, downgrade_to_format_0};
use crate::storage::FsStorage;
use crate::storage::sort::MIN_MEMORY;
use crate::sync::Arc;
use crate::test_support::algo::AllowAll;
use crate::test_support::env::Suppress;
use crate::test_support::r#gen::values::{mixed_property_value, offset_zoned};
use crate::test_support::{OWNER, lpg_test};
use crate::tx::Isolation;
use crate::types::decimal::Decimal;
use crate::types::lexical::{bit_eq, parse_annotated};
use crate::types::{IsoDuration, Value};
use crate::{ConstraintKind, Database, Entity, Options, Parameters, Session};

const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];
const FORMATS: [Format; 4] = [
    Format::Dump,
    Format::Csv,
    Format::JsonLines,
    Format::GraphMl,
];

/// A property of the closed type: its name, its declared type, and values of
/// that type, each in the form in which it is stored.
struct Column {
    name: String,
    ty: &'static str,
    values: Vec<Value>,
}

/// One property for each declared type, with the ends of its range.
fn columns() -> Vec<Column> {
    let two = |n: u32| num_bigint::BigInt::from(1) << n;
    let int = |n: num_bigint::BigInt| Value::integer(&n.to_string()).expect("an integer");
    let signed = |bits: u32| vec![int(-two(bits - 1)), int(two(bits - 1) - 1), Value::Int(0)];
    let unsigned = |bits: u32| vec![int(two(bits) - 1), int(two(bits - 1)), Value::Int(0)];
    let decimal = |n: i128, scale| Value::from(Decimal::new(n, scale).expect("a decimal"));
    let floats = |own: &[f64]| {
        let all = [0.0, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        (all.iter().chain(own).copied().map(Value::Float)).collect::<Vec<_>>()
    };
    let read = |texts: &[&str]| -> Vec<Value> {
        let one = |t: &&str| parse_annotated(t).unwrap_or_else(|| panic!("{t}"));
        texts.iter().map(one).collect()
    };
    let with = |mut a: Vec<Value>, b: Vec<Value>| {
        a.extend(b);
        a
    };
    let list = |v: Vec<Value>| Value::List(v.into());
    let bytes = |b: &[u8]| Value::Bytes(Arc::from(b));
    let most = 10i128.pow(38) - 1;
    let f16s = [65_504.0, 2f64.powi(-24), -2f64.powi(-14)];
    let f32s = [f64::from(f32::MAX), 2f64.powi(-149), f64::from(0.1f32)];
    let f64s = [f64::MAX, 5e-324, 0.1, f64::MIN_POSITIVE];
    let f128 = |t: &str| Value::float128(t).unwrap_or_else(|| panic!("{t}"));
    let f256 = |t: &str| Value::float256(t).unwrap_or_else(|| panic!("{t}"));
    let all: Vec<(&'static str, Vec<Value>)> = vec![
        ("INT8", signed(8)),
        ("INT16", signed(16)),
        ("INT32", signed(32)),
        ("INT64", signed(64)),
        ("INT128", signed(128)),
        ("INT256", signed(256)),
        ("UINT8", unsigned(8)),
        ("UINT16", unsigned(16)),
        ("UINT32", unsigned(32)),
        ("UINT64", unsigned(64)),
        ("UINT128", unsigned(128)),
        ("UINT256", unsigned(256)),
        (
            "DECIMAL(5, 2)",
            vec![decimal(150, 2), decimal(-99_999, 2), decimal(0, 2)],
        ),
        ("DECIMAL(38, 0)", vec![decimal(most, 0), decimal(-most, 0)]),
        ("DECIMAL(38, 38)", vec![decimal(1, 38), decimal(-most, 38)]),
        ("FLOAT16", floats(&f16s)),
        ("FLOAT32", floats(&f32s)),
        ("FLOAT64", floats(&f64s)),
        (
            "FLOAT128",
            with(
                floats(&f64s),
                vec![f128("0.1"), f128("-1E4932"), f128("1E-4960")],
            ),
        ),
        (
            "FLOAT256",
            with(
                floats(&f64s),
                vec![f256("0.1"), f256("-1E78913"), f256("1E-78970")],
            ),
        ),
        ("BOOL", vec![Value::Bool(true), Value::Bool(false)]),
        (
            "STRING(3)",
            vec![
                Value::string(""),
                Value::string("é𝄞\0"),
                Value::string("  "),
            ],
        ),
        (
            "CHAR(3)",
            vec![
                Value::string("a  "),
                Value::string("   "),
                Value::string("\r\n;"),
            ],
        ),
        ("BYTES(2)", vec![bytes(b""), bytes(b"\0"), bytes(b"\xff\0")]),
        ("BINARY(2)", vec![bytes(b"\0\0"), bytes(b"a\0")]),
        ("DATE", vec![Value::Date(Date::MIN), Value::Date(Date::MAX)]),
        (
            "LOCAL TIME",
            read(&["LOCAL TIME:00:00:00", "LOCAL TIME:23:59:59.999999999"]),
        ),
        (
            "ZONED TIME",
            read(&[
                "ZONED TIME:00:00:00+00:00",
                "ZONED TIME:23:59:59.999999999-00:00:01",
                "ZONED TIME:00:00:00+18:00",
            ]),
        ),
        (
            "LOCAL DATETIME",
            vec![
                Value::LocalDateTime(DateTime::MIN),
                Value::LocalDateTime(DateTime::MAX),
            ],
        ),
        (
            "ZONED DATETIME",
            with(
                read(&[
                    "ZONED DATETIME:1854-06-27T23:59:55+05:53:28[Asia/Kolkata]",
                    "ZONED DATETIME:1854-06-27T23:59:55+05:53:20[Asia/Kolkata]",
                    "ZONED DATETIME:2026-10-25T01:30:00+01:00[Europe/Lisbon]",
                    "ZONED DATETIME:2026-10-25T01:30:00+00:00[Europe/Lisbon]",
                ]),
                [Timestamp::MIN, Timestamp::MAX]
                    .map(|t| {
                        let utc = t.to_zoned(jiff::tz::TimeZone::UTC).datetime();
                        offset_zoned(&utc.to_string(), 0)
                    })
                    .to_vec(),
            ),
        ),
        (
            "DURATION(YEAR TO MONTH)",
            vec![
                IsoDuration::new(-14, 0, 0, 0).expect("a duration").into(),
                IsoDuration::new(0, 0, 0, 0).expect("a duration").into(),
            ],
        ),
        (
            "DURATION(DAY TO SECOND)",
            vec![
                IsoDuration::new(0, -1, 86_400, 0)
                    .expect("a duration")
                    .into(),
                IsoDuration::new(0, 0, -1, 999_999_999)
                    .expect("a duration")
                    .into(),
            ],
        ),
        (
            "LIST<DECIMAL(5, 2)>",
            vec![list(vec![]), list(vec![decimal(100, 2), decimal(-1, 2)])],
        ),
        ("LIST<FLOAT16>", vec![list(floats(&f16s))]),
        ("LIST<UINT256>", vec![list(unsigned(256))]),
        (
            "LIST<CHAR(2)>",
            vec![list(vec![Value::string("; "), Value::string("\"\\")])],
        ),
    ];
    let odd = [
        "p q", "select", "it's", "x\"y", "é", "a`b", "E;F\\", "<&>", "a,b", "$type",
    ];
    all.into_iter()
        .enumerate()
        .map(|(i, (ty, values))| Column {
            name: odd
                .get(i)
                .map_or_else(|| format!("c{i}"), |n| (*n).to_owned()),
            ty,
            values,
        })
        .collect()
}

/// The labels of the closed type: `Base` alone, or with `a b` and any of the
/// two labels that these imply.
const SUB: [&str; 4] = ["Base", "a b", "it's", "é"];
/// Its undirected edge type.
const JOIN: &str = "u;v\"w";

/// The closed type with `columns` on every element.
fn closed(columns: &[Column]) -> String {
    let props: String = columns
        .iter()
        .map(|c| format!(", {} {}", quote(&c.name), c.ty))
        .collect();
    let (node, edge) = (
        format!("{{uid INT NOT NULL{props}}}"),
        format!("{{eid INT NOT NULL{props}}}"),
    );
    let [base, key, one, two] = SUB.map(quote);
    let join = quote(JOIN);
    format!(
        "{{(b:{base} {node}), (s:{base}&{key} => :{one}&{two} {node}), \
         (b)-[:R {edge}]->(b), (b)<-[:R {edge}]-(s), \
         (b)~[:{join} {edge}]~(s), (s)~[:{join} {edge}]~(s)}}"
    )
}

/// The elements of a graph, by `uid` and `eid`.
struct Drawn(Content);

impl Drawn {
    /// Elements of the type of [`closed`].
    fn of_type(columns: &[Column], n: usize, rng: &mut ChaCha8Rng) -> Drawn {
        let props = |i: usize, id: &str, rng: &mut ChaCha8Rng| {
            let mut p = vec![(id.to_owned(), Value::Int(i as i64))];
            for c in columns {
                // Each value once at least, and some absent.
                if i < c.values.len() || rng.random_bool(0.7) {
                    p.push((c.name.clone(), c.values[i % c.values.len()].clone()));
                }
            }
            p.sort_by(|a, b| a.0.cmp(&b.0));
            p
        };
        let mut nodes = Vec::new();
        for i in 0..2 * n {
            let mut labels = vec![SUB[0].to_owned()];
            if i >= n {
                labels.push(SUB[1].to_owned());
                labels.extend(
                    (SUB[2..].iter())
                        .filter(|_| rng.random())
                        .map(|l| (*l).to_owned()),
                );
            }
            labels.sort();
            nodes.push((i as i64, labels, props(i % n, "uid", rng)));
            let last = nodes.last_mut().expect("a node");
            let uid = last.2.iter_mut().find(|p| p.0 == "uid").expect("its uid");
            uid.1 = Value::Int(i as i64);
        }
        let mut edges = Vec::new();
        for i in 0..n {
            let (base, sub) = (rng.random_range(0..n), n + rng.random_range(0..n));
            let (a, b, directed) = match i % 6 {
                0 => (base, rng.random_range(0..n), true),
                1 => (sub, base, true),
                2 => (base, base, true),
                3 => (sub, base, false),
                4 => (sub, sub, false),
                _ => (n + rng.random_range(0..n), sub, false),
            };
            edges.push(edge(
                i,
                (a, b),
                if directed { "R" } else { JOIN },
                directed,
                props(i, "eid", rng),
            ));
        }
        Drawn(Content {
            nodes,
            edges,
            ids: Vec::new(),
        })
    }

    /// Elements of any labels, none included, with any property values.
    fn open(n: usize, rng: &mut ChaCha8Rng) -> Drawn {
        let edge_cases = edge_values();
        let props = |i: usize, id: &str, rng: &mut ChaCha8Rng| {
            let mut p = vec![(id.to_owned(), Value::Int(i as i64))];
            for name in ["w", "x y", "ID"] {
                match rng.random_range(0..3) {
                    0 => {}
                    1 => p.push((name.to_owned(), mixed_property_value(rng))),
                    _ => {
                        let at = rng.random_range(0..edge_cases.len());
                        p.push((name.to_owned(), edge_cases[at].clone()));
                    }
                }
            }
            p.sort_by(|a, b| a.0.cmp(&b.0));
            p
        };
        let nodes = (0..n)
            .map(|i| {
                let mut labels: Vec<String> = (SUB.iter())
                    .filter(|_| i % 4 != 0 && rng.random())
                    .map(|l| (*l).to_owned())
                    .collect();
                labels.sort();
                (i as i64, labels, props(i, "uid", rng))
            })
            .collect();
        let edges = (0..2 * n)
            .map(|i| {
                let a = rng.random_range(0..n);
                let b = if i % 4 == 0 {
                    a
                } else {
                    rng.random_range(0..n)
                };
                let ty = if rng.random() { "R" } else { JOIN };
                edge(i, (a, b), ty, rng.random(), props(i, "eid", rng))
            })
            .collect();
        Drawn(Content {
            nodes,
            edges,
            ids: Vec::new(),
        })
    }

    /// Inserts the elements into graph `g`, their values as parameters.
    async fn insert(&self, s: &Session, g: &str) {
        let map = |p: &[(String, Value)]| -> (String, Vec<Value>) {
            let text = (p.iter().enumerate()).map(|(i, (k, _))| format!("{}: $p{i}", quote(k)));
            let text = text.collect::<Vec<_>>().join(", ");
            (text, p.iter().map(|p| p.1.clone()).collect())
        };
        let run = async |gql: String, values: Vec<Value>, uids: [i64; 2]| {
            let names: Vec<String> = (0..values.len()).map(|i| format!("p{i}")).collect();
            let mut p: Vec<(&str, Value)> = names.iter().map(String::as_str).zip(values).collect();
            p.extend([("a", Value::Int(uids[0])), ("b", Value::Int(uids[1]))]);
            if let Err(e) = rows(s, &gql, &p).await {
                panic!("{gql}: {e}");
            }
        };
        for (_, labels, props) in &self.0.nodes {
            let labels: Vec<String> = labels.iter().map(|l| quote(l)).collect();
            let colon = if labels.is_empty() { "" } else { ":" };
            let (text, values) = map(props);
            let gql = format!("USE {g} INSERT (n{colon}{} {{{text}}})", labels.join("&"));
            run(gql, values, [0, 0]).await;
        }
        for (_, a, b, ty, props, directed) in &self.0.edges {
            let (text, values) = map(props);
            let body = format!("[:{} {{{text}}}]", quote(ty));
            let edge = match directed {
                true => format!("(a)-{body}->(b)"),
                false => format!("(b)~{body}~(a)"),
            };
            let gql = format!("USE {g} MATCH (a {{uid: $a}}), (b {{uid: $b}}) INSERT {edge}");
            run(gql, values, [*a, *b]).await;
        }
    }
}

type Edge = (i64, i64, i64, String, Vec<(String, Value)>, bool);

fn edge(
    i: usize,
    at: (usize, usize),
    ty: &str,
    directed: bool,
    props: Vec<(String, Value)>,
) -> Edge {
    let (a, b) = ends(at.0 as i64, at.1 as i64, directed);
    (i as i64, a, b, ty.to_owned(), props, directed)
}

/// The graph `name` of `db` holds `want`.
fn holds(db: &Database, name: &str, want: &Content, what: &str) {
    let e = db.engine_handle();
    let (g, ..) =
        graph_at(&e, &format!("/public/{name}")).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_same_in(want, &content(&e, g), what, false);
}

/// The catalog as `show_catalog()` lists it.
async fn catalog(s: &Session) -> Vec<Vec<Value>> {
    let gql = "CALL show_catalog() YIELD name, type, definition \
               RETURN name, type, definition ORDER BY name";
    rows(s, gql, &[]).await.expect("the catalog")
}

lpg_test! {
    /// The elements of a closed graph and of an open one, through each format
    /// and import mode, a copy, a type made again from its listed definition,
    /// a dump of the database, a backup, a reopen and a migration.
    async fn a_graph_comes_back_whole(ctx) {
        let mut rng = ctx.stream("graph");
        let columns = columns();
        let n = columns.iter().map(|c| c.values.len()).max().expect("a column").max(ctx.at_least(18));
        let typed = Drawn::of_type(&columns, n, &mut rng);
        let open = Drawn::open(2 * n, &mut rng);
        let (db, s) = new_database(ctx).await;
        let run = async |gql: String| rows(&s, &gql, &[]).await.unwrap_or_else(|e| panic!("{gql}: {e}"));
        run(format!("CREATE GRAPH TYPE `a type` {}", closed(&columns))).await;
        run("CREATE GRAPH strict TYPED `a type`".into()).await;
        run("CREATE GRAPH loose ANY".into()).await;
        typed.insert(&s, "strict").await;
        open.insert(&s, "loose").await;
        let sources = [("strict", "TYPED `a type`", &typed.0), ("loose", "ANY", &open.0)];
        for (name, _, want) in sources {
            holds(&db, name, want, "as written");
        }

        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        for (name, ty, want) in sources {
            for (i, format) in FORMATS.into_iter().enumerate() {
                let files = match format {
                    Format::Csv => vec![format!("{name}{i}n"), format!("{name}{i}e")],
                    _ => vec![format!("{name}{i}")],
                };
                let refs: Vec<&str> = files.iter().map(String::as_str).collect();
                let scope = ExportScope::Graph(format!("/public/{name}"));
                s.export(scope, format, &dir, &refs).await.unwrap_or_else(|e| panic!("{format:?}: {e}"));
                for mode in MODES {
                    let what = format!("{name} {format:?} {mode:?}");
                    run(format!("CREATE GRAPH back {ty}")).await;
                    let mut req = request(format, "/public/back", &dir, &files, "report");
                    req.mode = mode;
                    let r = s.import(req).await.unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert_eq!(r.invalid, 0, "{what}");
                    holds(&db, "back", want, &what);
                    run("DROP GRAPH back".into()).await;
                    let _ = std::fs::remove_file(dir.join("report"));
                }
            }
            for copy in ["ANY".to_owned(), format!("LIKE {name}")] {
                run(format!("CREATE GRAPH back {copy} AS COPY OF {name}")).await;
                holds(&db, "back", want, &format!("a copy of {name}, {copy}"));
                run("DROP GRAPH back".into()).await;
            }
        }

        // The type made again takes every element, and is listed the same.
        let of = |list: &[Vec<Value>], name: &str| {
            let found = list.iter().find(|r| r[0] == Value::string(name));
            found.unwrap_or_else(|| panic!("{name}: {list:?}"))[2].clone()
        };
        let listed = catalog(&s).await;
        let Value::String(text) = of(&listed, "/public/a type") else {
            panic!("no definition: {listed:?}");
        };
        run(format!("CREATE GRAPH TYPE again {text}")).await;
        assert_eq!(of(&catalog(&s).await, "/public/again"), Value::string(&text));
        run("CREATE GRAPH back TYPED again AS COPY OF strict".into()).await;
        holds(&db, "back", &typed.0, "a type made again");
        run("DROP GRAPH back".into()).await;
        run("DROP GRAPH TYPE again".into()).await;

        s.export(ExportScope::Database, Format::Dump, &dir, &["all"]).await.expect("a dump");
        let other = ctx.new_database().await;
        let t = other.session(OWNER, None, None).await.expect("a session");
        let req = ImportRequest::new(Format::Dump, ImportTarget::Database, &dir, "all", "report");
        assert_eq!(t.import(req).await.expect("an import").invalid, 0);
        assert_eq!(catalog(&t).await, listed, "a dump of the database");
        let whole = |db: &Database, what: &str| {
            for (name, _, want) in sources {
                holds(db, name, want, &format!("{name}, {what}"));
            }
        };
        whole(&other, "a dump of the database");
        drop(t);
        other.close().await.expect("close");

        let artefact = ctx.temp_dir().join("backup");
        std::fs::create_dir(&artefact).expect("a directory");
        db.backup(&artefact).await.expect("a backup");
        let back = ctx.restore_database(&artefact).await;
        whole(&back, "a backup");
        back.close().await.expect("close");
        let location = db.inner.location.clone();
        drop(s);
        db.close().await.expect("close");
        downgrade_to_format_0(&location);
        assert!(migrate_with(&location, &FsStorage, &TEST_FORMATS).expect("migrate").is_some());
        let db = ctx.open_database(&location).await;
        whole(&db, "a migration");
        let s = db.session(OWNER, None, None).await.expect("a session");
        assert_eq!(catalog(&s).await, listed, "a migration");
        let problems = db.check_integrity().await.expect("the check").problems;
        assert!(problems.is_empty(), "{problems:?}");
        drop(s);
        db.close().await.expect("close");
    }
}

lpg_test! {
    /// Values that a closed graph adjusted to their declared types when they
    /// were written: what is stored, not what was given, comes back from each
    /// format, into a graph of the type and into an open one, from copies, a
    /// backup and a migration.
    async fn an_adjusted_value_comes_back_as_it_is_stored(ctx) {
        let (db, s) = new_database(ctx).await;
        let run = async |gql: String| rows(&s, &gql, &[]).await.unwrap_or_else(|e| panic!("{gql}: {e}"));
        let props = "c CHAR(5), b BINARY(3), d DECIMAL(4, 2), f FLOAT32, s STRING(3), \
                     l LIST<DECIMAL(4, 2)>";
        let given = "c: 'ab', b: X'01', d: 1, f: 0.1E0, s: 'abc  ', l: [1, 2]";
        run(format!(
            "CREATE GRAPH source {{(a:A => :B {{uid INT, {props}}}), (a)~[:R {{eid INT, {props}}}]~(a)}}"
        ))
        .await;
        run(format!("USE source INSERT (a:A&B {{uid: 1, {given}}})~[:R {{eid: 1, {given}}}]~(a)")).await;
        let decimal = |n| Value::from(Decimal::new(n, 2).expect("a decimal"));
        let stored = |id: &str| {
            let mut p: Vec<(String, Value)> = [
                (id, Value::Int(1)),
                ("c", Value::string("ab   ")),
                ("b", Value::Bytes(Arc::from(&b"\x01\0\0"[..]))),
                ("d", decimal(100)),
                ("f", Value::Float(f64::from(0.1f32))),
                ("s", Value::string("abc")),
                ("l", Value::List(vec![decimal(100), decimal(200)].into())),
            ]
            .map(|(k, v)| (k.to_owned(), v))
            .to_vec();
            p.sort_by(|a, b| a.0.cmp(&b.0));
            p
        };
        let want = Content {
            nodes: vec![(1, vec!["A".to_owned(), "B".to_owned()], stored("uid"))],
            edges: vec![edge(1, (1, 1), "R", false, stored("eid"))],
            ids: Vec::new(),
        };
        holds(&db, "source", &want, "as written");
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        for (i, format) in FORMATS.into_iter().enumerate() {
            let files = match format {
                Format::Csv => vec![format!("{i}n"), format!("{i}e")],
                _ => vec![format!("{i}")],
            };
            let refs: Vec<&str> = files.iter().map(String::as_str).collect();
            let scope = ExportScope::Graph("/public/source".into());
            s.export(scope, format, &dir, &refs).await.expect("an export");
            for mode in MODES {
                for ty in ["LIKE source", "ANY"] {
                    let what = format!("{format:?} {mode:?} {ty}");
                    run(format!("CREATE GRAPH back {ty}")).await;
                    let mut req = request(format, "/public/back", &dir, &files, "report");
                    req.mode = mode;
                    let r = s.import(req).await.unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert_eq!(r.invalid, 0, "{what}");
                    holds(&db, "back", &want, &what);
                    run("DROP GRAPH back".into()).await;
                    let _ = std::fs::remove_file(dir.join("report"));
                }
            }
        }
        run("CREATE GRAPH back LIKE source AS COPY OF source".into()).await;
        let artefact = ctx.temp_dir().join("backup");
        std::fs::create_dir(&artefact).expect("a directory");
        db.backup(&artefact).await.expect("a backup");
        let location = db.inner.location.clone();
        drop(s);
        db.close().await.expect("close");
        downgrade_to_format_0(&location);
        assert!(migrate_with(&location, &FsStorage, &TEST_FORMATS).expect("migrate").is_some());
        for (db, what) in [
            (ctx.restore_database(&artefact).await, "a backup"),
            (ctx.open_database(&location).await, "a migration"),
        ] {
            for g in ["source", "back"] {
                holds(&db, g, &want, &format!("{g}, {what}"));
            }
            // The type came too, and adjusts what is written now.
            let s = db.session(OWNER, None, None).await.expect("a session");
            rows(&s, "USE back INSERT (:A {uid: 2, c: 'x'})", &[]).await.expect("an insert");
            let got = rows(&s, "USE back MATCH (n {uid: 2}) RETURN n.c AS c", &[]).await;
            assert_eq!(got.expect("a row"), [[Value::string("x    ")]], "{what}");
            drop(s);
            db.close().await.expect("close");
        }
    }
}

/// Declared types that adjust a value, or refuse it, each with values on both
/// sides: those that fit, those that are adjusted and those that are refused.
fn assigned() -> Vec<(&'static str, Vec<Value>)> {
    let decimal = |n: i128, scale| Value::from(Decimal::new(n, scale).expect("a decimal"));
    let strings = |v: &[&str]| -> Vec<Value> { v.iter().map(|s| Value::string(s)).collect() };
    let bytes =
        |v: &[&[u8]]| -> Vec<Value> { (v.iter().map(|b| Value::Bytes(Arc::from(*b)))).collect() };
    let list = |v: Vec<Value>| Value::List(v.into());
    vec![
        ("CHAR(3)", strings(&["", "a", "abc", "abc  ", "abcd", "é𝄞"])),
        (
            "STRING(3)",
            strings(&["a", "a ", "abc ", "   ", "    ", "ab c"]),
        ),
        ("STRING(2, 3)", strings(&["a", "ab", "ab  ", "abcd"])),
        ("BINARY(2)", bytes(&[b"", b"a", b"ab", b"ab\0", b"abc"])),
        ("BYTES(2)", bytes(&[b"", b"a\0", b"a\0\0", b"abc"])),
        (
            "DECIMAL(4, 2)",
            vec![
                Value::Int(1),
                Value::Int(100),
                decimal(1, 0),
                decimal(1005, 3),
                decimal(99_994, 3),
                decimal(99_995, 3),
                decimal(100, 2),
                Value::Float(1.5),
            ],
        ),
        (
            "FLOAT32",
            vec![
                Value::Float(0.1),
                Value::Float(1.5),
                Value::Float(-0.0),
                Value::Float(1e39),
                Value::Float(1e-50),
                Value::Int(1),
            ],
        ),
        (
            "FLOAT16",
            vec![
                Value::Float(0.1),
                Value::Float(65_520.0),
                Value::Float(65_519.0),
            ],
        ),
        (
            "INT8",
            vec![Value::Int(127), Value::Int(128), decimal(10, 1)],
        ),
        (
            "LIST<DECIMAL(4, 2)>",
            vec![
                list(vec![]),
                list(vec![Value::Int(1), Value::Int(2)]),
                list(vec![decimal(15, 1), decimal(1005, 3)]),
                list(vec![decimal(100, 2)]),
                list(vec![Value::Int(100)]),
            ],
        ),
        (
            "LIST<CHAR(2)>",
            vec![
                list(strings(&["a", "ab", "ab  "])),
                list(strings(&["a", "abc"])),
                Value::string("ab"),
            ],
        ),
    ]
}

lpg_test! {
    /// A graph of an open type goes into a closed one as `INSERT` writes the
    /// same values (rmp #557): each format, by each import mode, stores the
    /// same bits, and refuses the same elements with the same GQLSTATUS.
    async fn an_open_graph_goes_into_a_closed_one_as_insert_writes_it(ctx) {
        let mut rng = ctx.stream("assigned");
        let n = ctx.at_least(3);
        let types = assigned();
        let declared: Vec<String> = (types.iter().enumerate()).map(|(i, (t, _))| format!("p{i} {t}")).collect();
        let declared = declared.join(", ");
        let (db, s) = new_database(ctx).await;
        let run = async |gql: String| rows(&s, &gql, &[]).await.unwrap_or_else(|e| panic!("{gql}: {e}"));
        run(format!(
            "CREATE GRAPH TYPE t {{(a:A {{uid INT, {declared}}}), (a)-[:R {{eid INT, {declared}}}]->(a), \
             (a)~[:U {{eid INT, {declared}}}]~(a)}}"
        ))
        .await;
        run("CREATE GRAPH want TYPED t".into()).await;
        run("CREATE GRAPH loose ANY".into()).await;
        for g in ["want", "loose"] {
            run(format!("USE {g} INSERT (:A {{uid: 0}})")).await;
        }
        // The code of each refused element: a node by its `uid`, an edge by its
        // `eid`, negated.
        let mut codes: BTreeMap<i64, String> = BTreeMap::new();
        let (mut uid, mut stored) = (0i64, [0usize; 2]);
        for (i, (ty, values)) in types.iter().enumerate() {
            let drawn: Vec<Value> = (0..n).map(|_| mixed_property_value(&mut rng)).collect();
            for v in values.iter().chain(&drawn) {
                uid += 1;
                for (k, text) in [
                    format!("INSERT (:A {{uid: $id, p{i}: $v}})"),
                    if uid % 2 == 0 {
                        format!("MATCH (a {{uid: 0}}) INSERT (a)-[:R {{eid: $id, p{i}: $v}}]->(a)")
                    } else {
                        format!("MATCH (a {{uid: 0}}) INSERT (a)~[:U {{eid: $id, p{i}: $v}}]~(a)")
                    },
                ]
                .into_iter()
                .enumerate()
                {
                    let p = [("id", Value::Int(uid)), ("v", v.clone())];
                    let open = rows(&s, &format!("USE loose {text}"), &p).await;
                    open.unwrap_or_else(|e| panic!("{ty} {}: {e}", short(v)));
                    match rows(&s, &format!("USE want {text}"), &p).await {
                        Ok(_) => stored[k] += 1,
                        Err(e) => {
                            codes.insert([uid, -uid][k], e.code().to_owned());
                        }
                    }
                }
            }
        }
        for c in ["22001", "22003", "22G03", "G2000"] {
            assert!(codes.values().any(|x| x == c), "no value fails with {c}: {codes:?}");
        }
        let e = db.engine_handle();
        // Each element of the source by its identifier, which the files hold.
        let mut named: BTreeMap<String, i64> = BTreeMap::new();
        // The refused edges in the order of the files.
        let mut edges = Vec::new();
        {
            let of = |props: &[(String, Value)], key: &str| {
                let found = props.iter().find(|p| p.0 == key).map(|p| p.1.clone());
                let Some(Value::Int(i)) = found else { panic!("{key}: {props:?}") };
                i
            };
            let mut tx = e.begin(Isolation::Snapshot).expect("a transaction");
            let g = tx.graph(graph_at(&e, "/public/loose").expect("a graph").0).expect("a graph");
            each_node(&e, &mut tx, &g, &mut |n| {
                named.insert(n.id.to_string(), of(&n.props, "uid"));
                Ok(())
            })
            .expect("the nodes");
            each_edge(&e, &mut tx, &g, &mut |x| {
                let id = -of(&x.props, "eid");
                named.insert(x.id.to_string(), id);
                edges.extend(codes.contains_key(&id).then_some(id));
                Ok(())
            })
            .expect("the edges");
            tx.abort();
        }
        let of = |name: &str| content(&e, graph_at(&e, &format!("/public/{name}")).expect("a graph").0);
        let want = of("want");
        assert_eq!((want.nodes.len(), want.edges.len()), (stored[0] + 1, stored[1]));

        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        for (i, format) in FORMATS.into_iter().enumerate() {
            let files = match format {
                Format::Csv => vec![format!("{i}n"), format!("{i}e")],
                _ => vec![format!("{i}")],
            };
            let refs: Vec<&str> = files.iter().map(String::as_str).collect();
            let scope = ExportScope::Graph("/public/loose".into());
            s.export(scope, format, &dir, &refs).await.expect("an export");
            for mode in MODES {
                let what = format!("{format:?} {mode:?}");
                run("CREATE GRAPH back TYPED t".into()).await;
                let mut req = request(format, "/public/back", &dir, &files, "aborted");
                req.mode = mode;
                let err = s.import(req).await.expect_err(&what);
                assert!(codes.values().any(|c| c == err.code()), "{what}: {err}");
                assert!(of("back").ids.is_empty(), "{what}");
                let mut req = request(format, "/public/back", &dir, &files, "report");
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
                let r = s.import(req).await.unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(r.invalid, codes.len() as u64, "{what}");
                assert_same_in(&want, &of("back"), &what, false);
                // A dump also lists the definitions that it did not create.
                let mut lines = report_lines(&dir, "report");
                lines.retain(|l| l.get("definition").is_none());
                assert_eq!(lines.len(), codes.len(), "{what}");
                assert!(lines.iter().all(|l| !l["record"].is_null()), "{what}: {lines:?}");
                // An edge of a CSV file has no identifier.
                lines.sort_by_key(|l| l["record"].as_u64());
                let mut unnamed = edges.iter();
                let got: BTreeMap<i64, String> = (lines.iter())
                    .map(|l| {
                        let of = match l["id"].as_str() {
                            // GraphML writes `n1` and `e1`.
                            Some(id) => named[id.trim_start_matches(['n', 'e'])],
                            None => *unnamed.next().unwrap_or_else(|| panic!("{what}: {l}")),
                        };
                        (of, l["gqlstatus"].as_str().expect("a code").to_owned())
                    })
                    .collect();
                assert_eq!(got, codes, "{what}");
                run("DROP GRAPH back".into()).await;
                for f in ["aborted", "report"] {
                    std::fs::remove_file(dir.join(f)).expect("a report");
                }
            }
        }
        drop(s);
        db.close().await.expect("close");
    }
}

lpg_test! {
    /// A uniqueness constraint and an index of a closed graph see the values
    /// that an import stores, not those of the file: two strings that only
    /// their padding tells apart are one value, as for `INSERT`.
    async fn a_constraint_sees_the_adjusted_values_of_an_import(ctx) {
        let (db, s) = new_database(ctx).await;
        let run = async |gql: String| rows(&s, &gql, &[]).await.unwrap_or_else(|e| panic!("{gql}: {e}"));
        run("CREATE GRAPH loose ANY".into()).await;
        let nodes = ["(:A {uid: 1, s: 'abc'})", "(:A {uid: 2, s: 'abc  '})", "(:A {uid: 3, s: 'ab'})"];
        for n in nodes {
            run(format!("USE loose INSERT {n}")).await;
        }
        let closed = async |name: &str| {
            run(format!("CREATE GRAPH {name} {{(:A {{uid INT, s STRING(3)}})}}")).await;
            let path = format!("/public/{name}");
            s.create_constraint(&path, ConstraintKind::Unique, Entity::Node, "A", &["s"])
                .await
                .expect("a constraint");
        };
        closed("want").await;
        run(format!("USE want INSERT {}, {}", nodes[0], nodes[2])).await;
        let refused = rows(&s, &format!("USE want INSERT {}", nodes[1]), &[]).await;
        let code = refused.expect_err("a value in use").code().to_owned();
        assert_eq!(code, "22N79");
        let e = db.engine_handle();
        let of = |name: &str| content(&e, graph_at(&e, &format!("/public/{name}")).expect("a graph").0);
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        for (i, format) in FORMATS.into_iter().enumerate() {
            let files = match format {
                Format::Csv => vec![format!("{i}n"), format!("{i}e")],
                _ => vec![format!("{i}")],
            };
            let refs: Vec<&str> = files.iter().map(String::as_str).collect();
            let scope = ExportScope::Graph("/public/loose".into());
            s.export(scope, format, &dir, &refs).await.expect("an export");
            for mode in MODES {
                let what = format!("{format:?} {mode:?}");
                closed("back").await;
                let mut req = request(format, "/public/back", &dir, &files, "report");
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
                let r = s.import(req).await.unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(r.invalid, 1, "{what}");
                assert_eq!(report_lines(&dir, "report")[0]["gqlstatus"], code.as_str(), "{what}");
                assert_same_in(&of("want"), &of("back"), &what, false);
                let found = run("USE back MATCH (n:A {s: 'abc'}) RETURN n.uid AS u".into()).await;
                assert_eq!(found, [[Value::Int(1)]], "{what}");
                run("DROP GRAPH back".into()).await;
                std::fs::remove_file(dir.join("report")).expect("a report");
            }
        }
        let problems = db.check_integrity().await.expect("the check").problems;
        assert!(problems.is_empty(), "{problems:?}");
        drop(s);
        db.close().await.expect("close");
    }
}

/// Names of record fields that a format or GQL gives a meaning.
const FIELDS: [&str; 18] = [
    "a",
    "A",
    "1",
    " ",
    "b c",
    "`",
    "\"",
    "'",
    ":",
    ",",
    "}",
    "\\",
    "\n",
    "é",
    "null",
    "$type",
    "$lpg_type",
    "$value",
];

/// A value nested to `depth` at most: a null, a list or a record, or one of
/// `leaves` or of the generator.
fn nested(rng: &mut ChaCha8Rng, leaves: &[Value], depth: u32) -> Value {
    match rng.random_range(0..if depth == 0 { 4 } else { 8 }) {
        0 => Value::Null,
        1 | 2 => leaves[rng.random_range(0..leaves.len())].clone(),
        3 => mixed_property_value(rng),
        4 | 5 => {
            let n = rng.random_range(0..4);
            let items: Vec<_> = (0..n).map(|_| nested(rng, leaves, depth - 1)).collect();
            Value::List(items.into())
        }
        _ => {
            let mut names = FIELDS;
            names.shuffle(rng);
            let n = rng.random_range(0..4);
            let fields: Vec<_> = (names[..n].iter())
                .map(|name| (Arc::from(*name), nested(rng, leaves, depth - 1)))
                .collect();
            Value::Record(fields.into())
        }
    }
}

/// Each of [`FIELDS`] once, then `n` seeded values.
fn nested_values(rng: &mut ChaCha8Rng, n: usize) -> Vec<Value> {
    let mut leaves = edge_values();
    // The largest texts of that suite would only make the rows long.
    leaves.retain(|v| !matches!(v, Value::String(s) if s.len() > 1 << 10));
    let one = |(i, name): (usize, &&str)| {
        let inner = Value::List(vec![Value::Null, Value::Int(i as i64)].into());
        Value::Record(vec![(Arc::from(*name), inner)].into())
    };
    let mut out: Vec<Value> = FIELDS.iter().enumerate().map(one).collect();
    out.extend((0..n).map(|_| nested(rng, &leaves, 4)));
    out
}

/// `got`, rows of a number and a value, holds `want` in order.
fn compare(wrong: &mut Wrong, how: &str, want: &[Value], got: &[Vec<Value>]) {
    if got.len() != want.len() {
        wrong.add(format!("{how}: {} rows of {}", got.len(), want.len()));
        return;
    }
    for (i, (r, v)) in got.iter().zip(want).enumerate() {
        if r[0] != Value::Int(i as i64) || !bit_eq(&r[1], v) {
            wrong.add(format!("{how}: {} came out as {}", short(v), short(r)));
        }
    }
}

/// The rows of a query result exported in `format` to `file`.
fn exported(file: &Path, format: Format) -> Vec<Vec<Value>> {
    if format == Format::JsonLines {
        let text = std::fs::read_to_string(file).expect("an export");
        let row = |line: &str| {
            let m: serde_json::Value = serde_json::from_str(line).expect("a line");
            ["u", "v"].map(|c| match &m[c] {
                serde_json::Value::Null => Value::Null,
                j => from_json(j).unwrap_or_else(|e| panic!("{j}: {e}")),
            })
        };
        return text.lines().map(|l| row(l).to_vec()).collect();
    }
    let mut r = csv::Reader::from_path(file).expect("an export");
    let head = r.headers().expect("a header").clone();
    assert_eq!(
        head.iter().collect::<Vec<_>>(),
        ["u:long", "v:lpg:annotated"]
    );
    r.records()
        .map(|r| {
            let r = r.expect("a record");
            let v = match &r[1] {
                "" => Value::Null,
                t => parse_annotated(t).unwrap_or_else(|| panic!("{t}")),
            };
            vec![Value::Int(r[0].parse().expect("a number")), v]
        })
        .collect()
}

lpg_test! {
    /// Nested values: as parameters of a statement and of a session, through
    /// operators in memory and in spill files, and in an exported result.
    async fn a_nested_value_comes_back_whole(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let sink = Arc::new(RecordingSink::default());
        let db = ctx.new_database_with(Options::new(Arc::new(AllowAll)).with_metrics(sink.clone())).await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        // Enough rows to spill, whatever values are drawn.
        let n = ctx.at_least(1000);
        let vs = nested_values(&mut ctx.stream("nested"), n);
        let mut wrong = Wrong::default();
        for v in &vs {
            wrong.one("a parameter", v, &rows(&s, "RETURN $v AS v", &[("v", v.clone())]).await);
        }
        for v in vs.iter().take(60) {
            let p = [("v", v.clone())];
            rows(&s, "SESSION SET VALUE $kept = $v", &p).await.expect("a session parameter");
            wrong.one("a session parameter", v, &rows(&s, "RETURN $kept AS v", &[]).await);
        }
        let all: Vec<Value> = (vs.iter().enumerate())
            .map(|(i, v)| {
                let u = (Arc::from("u"), Value::Int(i as i64));
                Value::Record(vec![u, (Arc::from("v"), v.clone())].into())
            })
            .collect();
        let all = Value::List(all.into());
        for spill in [None, Some(MIN_MEMORY)] {
            *db.engine_handle().core().spill_quota_override.lock().expect("a lock") = spill;
            for body in [
                "RETURN r.u AS u, r.v AS v ORDER BY u DESC",
                "RETURN r.u AS u, r.v AS v ORDER BY v",
                "RETURN DISTINCT r.u AS u, r.v AS v",
                "RETURN r.u AS u, r.v AS v, COUNT(*) AS c",
                "RETURN r.u AS u, COLLECT_LIST(r.v) AS v",
                "RETURN r.u AS u, r.v AS v UNION RETURN 0 AS u, $first AS v",
            ] {
                let gql = format!("FOR r IN $all {body}");
                let how = format!("{gql} (spill {spill:?})");
                let before = sink.snapshot();
                let p = [("all", all.clone()), ("first", vs[0].clone())];
                let mut got = rows(&s, &gql, &p).await.unwrap_or_else(|e| panic!("{how}: {e}"));
                let bytes = sink.snapshot().since(&before).counter(SPILL_BYTES);
                assert!(spill.is_none() || bytes > 0, "precondition: {how} spills");
                got.sort_by_key(|r| if let Value::Int(i) = r[0] { i } else { -1 });
                if gql.contains("COLLECT_LIST") {
                    // An aggregate leaves nulls out.
                    for r in &mut got {
                        let Value::List(l) = &r[1] else { panic!("{r:?}") };
                        let v = l.first().cloned().unwrap_or(Value::Null);
                        r[1] = v;
                    }
                }
                compare(&mut wrong, &how, &vs, &got);
            }
        }
        *db.engine_handle().core().spill_quota_override.lock().expect("a lock") = None;
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).expect("a directory");
        for format in [Format::JsonLines, Format::Csv] {
            let scope = ExportScope::Query {
                gql: "FOR r IN $all RETURN r.u AS u, r.v AS v ORDER BY u".into(),
                parameters: Parameters::from([("all".to_owned(), all.clone())]),
            };
            let name = format!("{format:?}");
            s.export(scope, format, &dir, &[&name]).await.expect("an export");
            compare(&mut wrong, &name, &vs, &exported(&dir.join(&name), format));
        }
        drop(s);
        db.close().await.expect("close");
        wrong.end();
    }
}

#[cfg(feature = "bolt")]
mod over_bolt {
    use super::*;
    use crate::bolt::{ClientError, Data, TxOptions, Version};
    use crate::suites::bolt::{client, rows as ask, server};

    /// Whether every version carries `v`: a number that neither INT64 nor
    /// FLOAT64 holds has no form in Bolt.
    fn carried(v: &Value) -> bool {
        match v {
            Value::Numeric(_) => false,
            Value::List(l) => l.iter().all(carried),
            Value::Record(r) => r.iter().all(|f| carried(&f.1)),
            _ => true,
        }
    }

    /// Whether `d` is `v`, with [`Data::Unsupported`] in the place of each
    /// number that Bolt does not carry, and nowhere else.
    fn is(d: &Data, v: &Value) -> bool {
        match (d, v) {
            (Data::Value(d), v) => bit_eq(d, v),
            (Data::Unsupported(_), Value::Numeric(_)) => true,
            (Data::List(d), Value::List(v)) => {
                d.len() == v.len() && d.iter().zip(v.iter()).all(|(d, v)| is(d, v))
            }
            (Data::Map(d), Value::Record(v)) => {
                d.len() == v.len()
                    && d.iter()
                        .zip(v.iter())
                        .all(|(d, v)| d.0 == v.0 && is(&d.1, &v.1))
            }
            _ => false,
        }
    }

    fn are(d: &[(Arc<str>, Data)], want: &[(String, Value)]) -> bool {
        let mut d: Vec<_> = d.iter().collect();
        d.sort_by(|a, b| a.0.cmp(&b.0));
        d.len() == want.len()
            && d.iter()
                .zip(want)
                .all(|(d, w)| *d.0 == *w.0 && is(&d.1, &w.1))
    }

    lpg_test! {
        /// Each version, values both ways and elements from the server: what
        /// arrives is what was sent, and only a number that Bolt has no form
        /// for is refused, or arrives as unsupported from 6.0.
        async fn a_value_comes_back_whole(ctx) {
            let (db, s) = new_database(ctx).await;
            let server = server(&db);
            let n = ctx.at_least(150);
            let mut vs = edge_values();
            vs.extend(columns().into_iter().flat_map(|c| c.values));
            vs.extend(nested_values(&mut ctx.stream("nested"), n));
            vs.retain(|v| !matches!(v, Value::String(s) if s.len() > 1 << 10));
            let open = Drawn::open(40, &mut ctx.stream("graph"));
            open.insert(&s, "lpg").await;
            let mut wrong = Wrong::default();
            let plainly = TxOptions::default();
            for version in Version::SUPPORTED {
                let late = (version.major, version.minor) >= (6, 0);
                let mut c = client(&server, version).await;
                for v in &vs {
                    let p = Parameters::from([("v".to_owned(), v.clone())]);
                    // A parameter has no form for what Bolt does not carry.
                    match ask(&mut c, "RETURN $v AS v", &p, &plainly).await {
                        Ok(r) if carried(v) && is(&r[0][0], v) => {}
                        Err(ClientError::Request(_)) if !carried(v) => {}
                        r => wrong.add(format!("{version:?}: {} came back as {}", short(v), short(&r))),
                    }
                }
                let none = Parameters::new();
                for (uid, labels, props) in &open.0.nodes {
                    let gql = format!("MATCH (n {{uid: {uid}}}) RETURN n");
                    let whole = props.iter().all(|p| carried(&p.1));
                    match ask(&mut c, &gql, &none, &plainly).await {
                        Ok(r) if whole || late => {
                            let Data::Node(got) = &r[0][0] else { panic!("{r:?}") };
                            let mut l: Vec<String> = got.labels.iter().map(|l| l.to_string()).collect();
                            l.sort();
                            if l != *labels || !are(&got.properties, props) {
                                wrong.add(format!("{version:?}: {props:?} came as {got:?}"));
                            }
                        }
                        Err(_) if !whole && !late => c = client(&server, version).await,
                        r => wrong.add(format!("{version:?}: node {props:?}: {}", short(&r))),
                    }
                }
                for (eid, a, b, ty, props, directed) in &open.0.edges {
                    let gql = match directed {
                        true => format!("MATCH (a)-[e {{eid: {eid}}}]->(b) RETURN e, ELEMENT_ID(a), ELEMENT_ID(b), a.uid, b.uid"),
                        // One row for each side of it.
                        false => format!("MATCH (a)~[e {{eid: {eid}}}]~(b) RETURN e, ELEMENT_ID(a), ELEMENT_ID(b), a.uid, b.uid LIMIT 1"),
                    };
                    let whole = props.iter().all(|p| carried(&p.1));
                    match ask(&mut c, &gql, &none, &plainly).await {
                        Ok(r) if whole || late => {
                            let [Data::Edge(got), x, y, i, j] = &r[0][..] else { panic!("{r:?}") };
                            let id = |d: &Data| match d {
                                Data::Value(Value::String(s)) => s.clone(),
                                d => panic!("{d:?}"),
                            };
                            let uid = |d: &Data| match d {
                                Data::Value(Value::Int(i)) => *i,
                                d => panic!("{d:?}"),
                            };
                            let mut found = (got.start.1.clone(), got.end.1.clone());
                            let mut sides = (id(x), id(y));
                            if !directed {
                                // Its two ends have no order.
                                if found.0 > found.1 { std::mem::swap(&mut found.0, &mut found.1); }
                                if sides.0 > sides.1 { std::mem::swap(&mut sides.0, &mut sides.1); }
                            }
                            let same = ends(uid(i), uid(j), *directed) == (*a, *b)
                                && found == sides
                                && *got.kind == **ty
                                && are(&got.properties, props);
                            if !same || r.len() != 1 {
                                wrong.add(format!("{version:?}: edge {eid} {a} {b} {ty} {props:?} came as {r:?}"));
                            }
                        }
                        Err(_) if !whole && !late => c = client(&server, version).await,
                        r => wrong.add(format!("{version:?}: edge {props:?}: {}", short(&r))),
                    }
                }
                c.close().await.expect("close");
            }
            drop((s, server));
            db.close().await.expect("close");
            wrong.end();
        }
    }
}

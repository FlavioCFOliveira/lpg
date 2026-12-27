//! Statements that must fail, or give exactly the value they state, instead
//! of storing or returning another one (rmp #436 to #446).

use super::tests::support::{error, rows, rows_in, session};
use super::{Params, collect, run};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::storage::engine::Engine;
use crate::sync::Arc;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;
use crate::types::duration::tests::dur;
use crate::types::lexical::{NoContents, annotated};
use crate::types::spatial::{Point, Srid};

fn params(v: Value) -> Params {
    Params::from([("p".to_string(), v)])
}

/// Runs `text` with `$p` in a transaction of its own, committed if it
/// succeeds; the error's GQLSTATUS otherwise.
fn attempt(e: &Engine, text: &str, p: &Params) -> Result<Vec<Vec<Value>>, String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = rows_in(&mut tx, text, p).map_err(|err| err.code().to_owned());
    if r.is_ok() {
        tx.commit().unwrap();
    }
    r
}

/// The one value of `RETURN <x>` as `<type name>:<lexical form>`, or the
/// error's GQLSTATUS.
fn value(e: &Engine, x: &str) -> Result<String, String> {
    attempt(e, &format!("RETURN {x} AS x"), &Params::new())
        .map(|r| annotated(&r[0][0], &NoContents))
}

fn count(e: &Engine) -> i64 {
    match rows(e, "MATCH (n) RETURN count(*) AS c")[0][0] {
        Value::Int(n) => n,
        ref v => panic!("{v:?}"),
    }
}

fn record(fields: &[(&str, Value)]) -> Value {
    let fields: Vec<_> = fields
        .iter()
        .map(|(n, v)| (Arc::from(*n), v.clone()))
        .collect();
    Value::Record(fields.into())
}

/// rmp #436: a literal and the functions read a text as the value it states,
/// or refuse it. The table is the one of the readers' test
/// ([`crate::types::tests::STATED`]).
#[test]
fn a_temporal_text_is_the_same_value_in_a_literal_and_in_a_function() {
    let (_d, e) = db();
    for (literal, text, want) in crate::types::tests::STATED {
        let refused = if *literal == "DURATION" {
            "22G0H"
        } else {
            "22007"
        };
        let expected = want.map(str::to_owned).ok_or(refused.to_owned());
        assert_eq!(
            value(&e, &format!("{literal} '{text}'")),
            expected,
            "{literal} '{text}'"
        );
        let functions: &[(&str, &str)] = match *literal {
            "DATE" => &[("DATE", "DATE:")],
            "TIME" => &[("LOCAL_TIME", "LOCAL TIME:"), ("ZONED_TIME", "ZONED TIME:")],
            "DATETIME" => &[
                ("LOCAL_DATETIME", "LOCAL DATETIME:"),
                ("ZONED_DATETIME", "ZONED DATETIME:"),
            ],
            _ => &[("DURATION", "DURATION:")],
        };
        for (f, kind) in functions {
            let expected = expected.clone().and_then(|v| {
                if v.starts_with(kind) {
                    Ok(v)
                } else if let Some(local) =
                    v.strip_prefix("LOCAL ").filter(|_| f.starts_with("ZONED_"))
                {
                    // A text without a zone is in the session's, the offset
                    // 0 here (GS15, rmp #551).
                    Ok(format!("ZONED {local}+00:00"))
                } else {
                    Err(refused.to_owned())
                }
            });
            assert_eq!(
                value(&e, &format!("{f}('{text}')")),
                expected,
                "{f}('{text}')"
            );
        }
    }
}

/// rmp #437: a field given twice to a temporal function, in any case, fails
/// with 22G05, or 22G07 for `DURATION`, from a literal and from a
/// parameter; the same name twice is no record at all, and fails with 42000
/// (rmp #559). A record that enters with a repeated name fails with 22N11
/// whatever the statement does with it.
#[test]
fn a_repeated_record_field_is_refused() {
    let (_d, e) = db();
    let one = Value::Int(1);
    for (f, field, upper, code) in [
        ("DATE", "year", "YEAR", "22G05"),
        ("LOCAL_TIME", "hour", "HOUR", "22G05"),
        ("ZONED_TIME", "hour", "Hour", "22G05"),
        ("LOCAL_DATETIME", "year", "YEAR", "22G05"),
        ("ZONED_DATETIME", "year", "yeaR", "22G05"),
        ("ZONED_DATETIME", "epochMillis", "epochmillis", "22G05"),
        ("DURATION", "days", "DAYS", "22G07"),
    ] {
        for (a, b) in [(field, field), (field, upper)] {
            let text = format!("INSERT (:T {{v: {f}({{\"{a}\": 1, \"{b}\": 2}})}})");
            let code = if a == b { "42000" } else { code };
            let err = error(&e, &text);
            assert_eq!(err.code(), code, "{text}: {err}");
        }
        // The grammar gives these functions a record constructor, whose
        // fields may be parameters, and no parameter as the record.
        for (a, b) in [(field, field), (field, upper)] {
            let text = format!("INSERT (:T {{v: {f}({{\"{a}\": $p, \"{b}\": $p}})}})");
            let code = if a == b { "42000" } else { code };
            assert_eq!(
                attempt(&e, &text, &params(one.clone())),
                Err(code.into()),
                "{text}"
            );
        }
        // One of each still works.
        let good = format!("RETURN {f}({{\"{upper}\": $p}}) AS x");
        attempt(&e, &good, &params(one.clone())).unwrap();
    }
    let twice = record(&[("a", one.clone()), ("b", Value::Null), ("a", Value::Int(2))]);
    let mut wide: Vec<(String, Value)> = (0..40).map(|i| (format!("f{i}"), one.clone())).collect();
    let as_record = |w: &[(String, Value)]| {
        record(
            &w.iter()
                .map(|(n, v)| (n.as_str(), v.clone()))
                .collect::<Vec<_>>(),
        )
    };
    attempt(&e, "RETURN $p AS x", &params(as_record(&wide))).unwrap();
    wide[39].0 = "f0".into();
    for v in [
        twice.clone(),
        Value::List(vec![Value::Null, twice.clone()].into()),
        record(&[("r", twice)]),
        as_record(&wide),
    ] {
        for text in [
            "RETURN $p AS x",
            "RETURN 1 AS x",
            "FOR r IN [$p] RETURN r.a AS x",
        ] {
            assert_eq!(
                attempt(&e, text, &params(v.clone())),
                Err("22N11".into()),
                "{text}"
            );
        }
    }
    assert_eq!(count(&e), 0);
}

/// rmp #438: every place that takes a condition reads TRUE, FALSE and NULL
/// alike and refuses any other value with 22G03, for a parameter, a property
/// and a computed value, over one row and over many.
#[test]
fn a_condition_that_is_not_a_truth_value_is_refused() {
    let kinds = [
        (Value::Bool(true), Some(true)),
        (Value::Bool(false), Some(false)),
        (Value::Null, Some(false)),
        (Value::Int(1), None),
        (Value::Int(0), None),
        (Value::Float(0.0), None),
        (Value::string("a"), None),
        (Value::string("true"), None),
        (Value::Bytes(Arc::from(&b"\x01"[..])), None),
        (Value::Date(jiff::civil::date(2020, 1, 1)), None),
        (dur(1, 0, 0, 0), None),
        (dur(0, 0, 1, 0), None),
        (
            Value::Point(Box::new(
                Point::new(Srid::Cartesian2D, &[1.0, 2.0]).unwrap(),
            )),
            None,
        ),
        (Value::List(vec![Value::Bool(true)].into()), None),
        (Value::List(vec![].into()), None),
    ];
    for (v, truth) in &kinds {
        for n in [1, 7] {
            let (_d, e) = db();
            let p = params(v.clone());
            for _ in 0..n {
                attempt(&e, "INSERT (:T {v: $p})", &p).unwrap();
            }
            for c in ["$p", "n.v", "COALESCE(NULL, n.v)", "COALESCE(NULL, $p)"] {
                let case = format!(
                    "MATCH (n:T) RETURN CASE WHEN {c} THEN 'yes' WHEN TRUE THEN 'no' ELSE 'none' END AS x"
                );
                let want = match truth {
                    Some(true) => Ok(vec![vec![Value::string("yes")]; n]),
                    Some(false) => Ok(vec![vec![Value::string("no")]; n]),
                    None => Err("22G03".into()),
                };
                assert_eq!(attempt(&e, &case, &p), want, "{case} of {v:?}");
                let kept = |all: usize| match truth {
                    Some(true) => Ok(vec![vec![Value::Int(all as i64)]]),
                    Some(false) => Ok(vec![vec![Value::Int(0)]]),
                    None => Err("22G03".to_string()),
                };
                for text in [
                    format!("MATCH (n:T) WHERE {c} RETURN count(*) AS x"),
                    format!("MATCH (n:T) FILTER {c} RETURN count(*) AS x"),
                    format!("MATCH (n:T) WHERE {c} AND TRUE RETURN count(*) AS x"),
                    format!("MATCH (n:T) WHERE {c} OR FALSE RETURN count(*) AS x"),
                    format!("MATCH (n:T) WHERE ({c}) IS TRUE RETURN count(*) AS x"),
                    format!(
                        "MATCH (n:T) WHERE EXISTS {{ MATCH (m:T) WHERE {c} }} RETURN count(*) AS x"
                    ),
                ] {
                    assert_eq!(attempt(&e, &text, &p), kept(n), "{text} of {v:?}");
                }
            }
            for h in ["$p", "COALESCE(NULL, $p)"] {
                let text = format!("SELECT count(*) AS x FROM lpg MATCH (n:T) HAVING {h}");
                let want = match truth {
                    Some(true) => Ok(vec![vec![Value::Int(n as i64)]]),
                    Some(false) => Ok(vec![]),
                    None => Err("22G03".into()),
                };
                assert_eq!(attempt(&e, &text, &p), want, "{text} of {v:?}");
            }
        }
    }
    // A literal is refused when the statement is compiled, as in WHERE.
    let (_d, e) = db();
    for text in [
        "RETURN CASE WHEN 1 THEN 2 END AS x",
        "SELECT count(*) AS x FROM lpg MATCH (n:T) HAVING 1",
    ] {
        assert_eq!(error(&e, text).code(), "42000", "{text}");
    }
}

/// rmp #439: `point` refuses a coordinate that is not finite and a latitude
/// outside −90 to 90 with 22N11, and stores nothing; it wraps a longitude,
/// as Neo4j; points on the limits are stored, and found by a search with
/// and without the point index.
#[test]
fn an_impossible_point_is_refused_and_one_on_the_limits_kept() {
    let (_d, e) = db();
    let call = |x: f64, y: f64, z: Option<f64>, srid: i64| {
        let p = Params::from([
            ("x".to_string(), Value::Float(x)),
            ("y".to_string(), Value::Float(y)),
            ("z".to_string(), z.map_or(Value::Null, Value::Float)),
            ("s".to_string(), Value::Int(srid)),
        ]);
        attempt(
            &e,
            "CALL point($x, $y, $z, $s) YIELD point INSERT (:P {loc: point})",
            &p,
        )?;
        attempt(&e, "MATCH (n:P) RETURN n.loc AS x", &Params::new()).map(|r| {
            let Value::Point(p) = &r[0][0] else {
                panic!("{r:?}")
            };
            rows(&e, "MATCH (n) DELETE n");
            p.coords().to_vec()
        })
    };
    let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    for b in bad {
        for (srid, z) in [
            (7203, None),
            (4326, None),
            (9157, Some(1.0)),
            (4979, Some(1.0)),
        ] {
            assert_eq!(call(b, 1.0, z, srid), Err("22N11".into()), "{b} {srid}");
            assert_eq!(call(1.0, b, z, srid), Err("22N11".into()), "{b} {srid}");
        }
        assert_eq!(call(1.0, 1.0, Some(b), 9157), Err("22N11".into()));
        assert_eq!(call(1.0, 1.0, Some(b), 4979), Err("22N11".into()));
    }
    for lat in [
        91.0,
        -91.0,
        90.0_f64.next_up(),
        (-90.0_f64).next_down(),
        1e300,
    ] {
        assert_eq!(call(0.0, lat, None, 4326), Err("22N11".into()), "{lat}");
        assert_eq!(
            call(0.0, lat, Some(1.0), 4979),
            Err("22N11".into()),
            "{lat}"
        );
        assert_eq!(call(0.0, lat, None, 7203), Ok(vec![0.0, lat]), "{lat}");
    }
    assert_eq!(count(&e), 0);
    for (lon, want) in [
        (181.0, -179.0),
        (-191.0, 169.0),
        (400.0, 40.0),
        (500.0, 140.0),
        (540.0, 180.0),
        (-540.0, -180.0),
        (180.0, 180.0),
        (-180.0, -180.0),
    ] {
        assert_eq!(call(lon, 1.0, None, 4326), Ok(vec![want, 1.0]), "{lon}");
    }
    // Every finite longitude ends inside the range.
    for lon in [1e300, -1e300, f64::MAX, f64::MIN] {
        assert!(
            call(lon, 1.0, None, 4326).unwrap()[0].abs() <= 180.0,
            "{lon}"
        );
    }

    let point = |c: &[f64]| Value::Point(Box::new(Point::new(Srid::Wgs84_2D, c).unwrap()));
    let limits = [
        [180.0, 90.0],
        [-180.0, 90.0],
        [180.0, -90.0],
        [-180.0, -90.0],
        [180.0, 0.0],
        [-180.0, 0.0],
    ];
    for c in &limits {
        attempt(&e, "INSERT (:P {loc: $p})", &params(point(c))).unwrap();
    }
    let near = |c: &[f64]| {
        let r = attempt(
            &e,
            "CALL point.nodesWithinDistance('P', 'loc', $p, 1e0) YIELD distance RETURN distance",
            &params(point(c)),
        );
        r.unwrap().len()
    };
    // The two texts of each place are one place.
    let found = || limits.iter().map(|c| near(c)).collect::<Vec<_>>();
    assert_eq!(found(), [2; 6]);
    let (l, k) = (
        e.token(TokenKind::Label, "P").unwrap(),
        e.token(TokenKind::PropertyKey, "loc").unwrap(),
    );
    e.create_index(
        crate::catalog::DEFAULT_GRAPH_ID,
        crate::index::SchemaKind::Point,
        crate::index::Entity::Node,
        l,
        &[k],
    )
    .unwrap();
    assert_eq!(found(), [2; 6]);
}

/// rmp #439: a record written before the check, with a point that can no
/// longer be made, is read, compared, ordered and deleted as before.
#[test]
fn a_stored_impossible_point_is_still_read() {
    let (_d, e) = db();
    let old = [
        Point::stored(Srid::Wgs84_2D, &[500.0, 91.0]).unwrap(),
        Point::stored(Srid::Wgs84_2D, &[f64::NAN, 0.0]).unwrap(),
        Point::stored(Srid::Cartesian2D, &[f64::INFINITY, 1.0]).unwrap(),
    ];
    for p in old {
        attempt(
            &e,
            "INSERT (:P {loc: $p})",
            &params(Value::Point(Box::new(p))),
        )
        .unwrap();
    }
    let r = rows(&e, "MATCH (n:P) RETURN [n.loc] AS l, n.loc AS x ORDER BY x");
    let text: Vec<String> = r.iter().map(|r| annotated(&r[1], &NoContents)).collect();
    assert_eq!(
        text,
        [
            "POINT:{srid: 4326, x: 500.0, y: 91.0}",
            "POINT:{srid: 4326, x: NaN, y: 0.0}",
            "POINT:{srid: 7203, x: Infinity, y: 1.0}",
        ]
    );
    let c = Value::Point(Box::new(Point::new(Srid::Wgs84_2D, &[0.0, 0.0]).unwrap()));
    let near = "CALL point.nodesWithinDistance('P', 'loc', $p, 1.0E9) YIELD node RETURN node";
    attempt(&e, near, &params(c)).unwrap();
    rows(&e, "MATCH (n:P) DELETE n");
    assert_eq!(count(&e), 0);
}

/// rmp #440: the nested query of `EXISTS`, `VALUE` and `SELECT … FROM`
/// holds only query statements. Any other, at any depth, fails with 42000
/// when it is compiled, and changes nothing.
#[test]
fn a_nested_query_may_not_modify_data() {
    let (_d, e) = db();
    rows(&e, "INSERT (:P {v: 0})-[:R {w: 0}]->(:P {v: 0})");
    let state = || {
        (
            rows(
                &e,
                "MATCH (n) RETURN count(*) AS c, sum(n.v) AS v, count(n.x) AS x",
            ),
            rows(&e, "MATCH ()-[r]->() RETURN count(*) AS c, sum(r.w) AS w"),
            rows(&e, "MATCH (n:L) RETURN count(*) AS c"),
            rows(&e, "CALL show_catalog() YIELD name RETURN count(name) AS c"),
        )
    };
    let before = state();
    let bodies = [
        "INSERT (:T)",
        "INSERT (t:T) RETURN 1 AS y",
        "MATCH (p:P) SET p.v = 1",
        "MATCH (p:P) SET p = {v: 1}",
        "MATCH (p:P) SET p:L",
        "MATCH (p:P) REMOVE p.v",
        "MATCH (p:P) REMOVE p:P",
        "MATCH (p:P) DETACH DELETE p",
        "MATCH (p:P) DETACH DELETE p RETURN 1 AS y",
        "MATCH ()-[r:R]->() DELETE r",
        "MATCH ()-[r:R]->() SET r.w = 1 RETURN 1 AS y",
        "USE lpg INSERT (:T)",
        "{ INSERT (:T) RETURN 1 AS y }",
        "{ { INSERT (:T) RETURN 1 AS y } }",
        "RETURN 1 AS z NEXT INSERT (:T) RETURN 1 AS y",
        "INSERT (:T) RETURN 1 AS z NEXT RETURN 1 AS y",
        "RETURN EXISTS { INSERT (:T) } AS y",
        "RETURN VALUE { INSERT (:T) RETURN 1 AS z } AS y",
        "MATCH (p:P) WHERE EXISTS { MATCH (q) SET q.v = 1 } RETURN 1 AS y",
        "SELECT z AS y FROM { INSERT (:T) RETURN 1 AS z }",
        "CREATE GRAPH g ANY",
        "CREATE SCHEMA /s",
        "CREATE GRAPH TYPE t { (:A) }",
        "DROP GRAPH lpg",
    ];
    for b in bodies {
        for text in [
            format!("RETURN EXISTS {{ {b} }} AS x"),
            format!("MATCH (a:P) WHERE EXISTS {{ {b} }} RETURN count(*) AS x"),
            format!("RETURN CASE WHEN NOT EXISTS {{ {b} }} THEN 1 END AS x"),
            format!("INSERT (:U {{v: EXISTS {{ {b} }}}})"),
            format!("RETURN VALUE {{ {b} }} AS x"),
            format!("SELECT y AS x FROM {{ {b} }}"),
        ] {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let r = rows_in(&mut tx, &text, &Params::new());
            tx.commit().ok();
            let err = r.expect_err(&text);
            assert_eq!(err.code(), "42000", "{text}: {err}");
        }
    }
    assert_eq!(state(), before);
    // A query still works in each place, also in a statement that writes.
    for (text, want) in [
        ("RETURN EXISTS { MATCH (p:P) RETURN p } AS x", true),
        ("RETURN EXISTS { MATCH (p:Q) RETURN p } AS x", false),
        ("RETURN EXISTS { { MATCH (p:P) RETURN p } } AS x", true),
        (
            "RETURN VALUE { MATCH (p:P) RETURN count(p) = 2 AS y } AS x",
            true,
        ),
        (
            "SELECT y AS x FROM { MATCH (p:P) RETURN count(p) = 2 AS y }",
            true,
        ),
        (
            "INSERT (:N) RETURN EXISTS { MATCH (p:P) RETURN p } AS x",
            true,
        ),
    ] {
        assert_eq!(rows(&e, text), [[Value::Bool(want)]], "{text}");
    }
    // A nested data-modifying statement is one of its own.
    rows(&e, "{ INSERT (:M) }");
    assert_eq!(
        rows(&e, "MATCH (n:M) RETURN count(*) AS c"),
        [[Value::Int(1)]]
    );
}

/// rmp #441: `SET v = {…}` with a key given twice fails with 22G0M, as the
/// other forms do, and leaves the element unchanged.
#[test]
fn a_repeated_key_in_set_is_refused() {
    let (_d, e) = db();
    rows(&e, "INSERT (:T {v: 1})-[:R {v: 1}]->(:U)");
    for text in [
        "MATCH (n:T) SET n = {a: 1, a: 2}",
        "MATCH ()-[r:R]->() SET r = {a: 1, a: 2}",
        "MATCH (n:T) SET n = {a: 1, b: 3, `a`: 1}",
        "MATCH (n:T) SET n.a = 1, n.a = 2",
        "INSERT (:T {a: 1, a: 2})",
    ] {
        assert_eq!(error(&e, text).code(), "22G0M", "{text}");
    }
    let both = "MATCH (n:T)-[r:R]->() RETURN n.v AS a, n.a AS b, r.v AS c, r.a AS d";
    let one = Value::Int(1);
    let null = Value::Null;
    assert_eq!(
        rows(&e, both),
        [[one.clone(), null.clone(), one.clone(), null.clone()]]
    );
    rows(&e, "MATCH (n:T) SET n = {a: 1, b: 2}");
    assert_eq!(rows(&e, both), [[null.clone(), one.clone(), one, null]]);
}

/// rmp #442: a component without a larger one fails with 22G06; every record
/// that stops at a component keeps its value.
#[test]
fn an_incomplete_temporal_record_is_refused() {
    let (_d, e) = db();
    let all = [
        "year",
        "month",
        "day",
        "hour",
        "minute",
        "second",
        "nanosecond",
    ];
    for (f, from, to) in [
        ("DATE", 0, 3),
        ("LOCAL_TIME", 3, 7),
        ("ZONED_TIME", 3, 7),
        ("LOCAL_DATETIME", 0, 7),
        ("ZONED_DATETIME", 0, 7),
    ] {
        let names = &all[from..to];
        for set in 1..1_u32 << names.len() {
            let fields: Vec<String> = (0..names.len())
                .filter(|i| set & 1 << i != 0)
                .map(|i| format!("\"{}\": 5", names[i]))
                .collect();
            let text = format!("{f}({{{}}})", fields.join(", "));
            // The fields of a complete record are the first ones.
            if set & (set + 1) != 0 {
                assert_eq!(value(&e, &text), Err("22G06".into()), "{text}");
                continue;
            }
            let part = |i: usize, low: u8| {
                if i < names.len() && set & 1 << i != 0 {
                    5
                } else {
                    low
                }
            };
            let clock = |i: usize| {
                let n = part(i + 3, 0);
                let frac = if n == 0 { "" } else { ".000000005" };
                format!(
                    "{:02}:{:02}:{:02}{frac}",
                    part(i, 0),
                    part(i + 1, 0),
                    part(i + 2, 0)
                )
            };
            let date = format!("0005-{:02}-{:02}", part(1, 1), part(2, 1));
            let want = match f {
                "DATE" => format!("DATE:{date}"),
                "LOCAL_TIME" => format!("LOCAL TIME:{}", clock(0)),
                "ZONED_TIME" => format!("ZONED TIME:{}+00:00", clock(0)),
                "LOCAL_DATETIME" => format!("LOCAL DATETIME:{date}T{}", clock(3)),
                _ => format!("ZONED DATETIME:{date}T{}+00:00", clock(3)),
            };
            assert_eq!(value(&e, &text), Ok(want), "{text}");
        }
    }
    assert_eq!(
        value(&e, "DATE({\"year\": 9999})"),
        Ok("DATE:9999-01-01".into())
    );
}

/// rmp #443: a `timezone` that is neither a zone name nor an offset fails
/// with 22G06.
#[test]
fn a_malformed_timezone_field_is_refused() {
    let (_d, e) = db();
    for (zone, offset) in [
        ("+01:00", Some("+01:00")),
        ("-05:00", Some("-05:00")),
        ("+01:00:30", Some("+01:00:30")),
        ("+0130", Some("+01:30")),
        ("+01", Some("+01:00")),
        ("Z", Some("+00:00")),
        ("UTC", Some("+00:00[UTC]")),
        (":30+01:00", None),
        (":30:30+01:00", None),
        (".5+01:00", None),
        ("+01:00 ", None),
        ("+01:60", None),
        ("01:00", None),
        ("", None),
        ("Mars/Phobos", None),
        ("localtime", None),
        ("posixrules", None),
    ] {
        for (record, at) in [
            (
                "ZONED_TIME({\"hour\": 12, \"timezone\": 'Z'})",
                "ZONED TIME:12:00:00",
            ),
            (
                "ZONED_DATETIME({\"year\": 2020, \"timezone\": 'Z'})",
                "ZONED DATETIME:2020-01-01T00:00:00",
            ),
        ] {
            let text = record.replace("'Z'", &format!("'{zone}'"));
            // A time keeps the offset of a zone, not its name.
            let want = offset
                .map(|o| match o.split_once('[') {
                    Some((o, _)) if record.starts_with("ZONED_TIME") => format!("{at}{o}"),
                    _ => format!("{at}{o}"),
                })
                .ok_or("22G06".to_string());
            assert_eq!(value(&e, &text), want, "{text}");
        }
    }
    let named = "ZONED_DATETIME({\"year\": 2020, \"month\": 7, \"timezone\": 'Europe/Lisbon'})";
    let want = "ZONED DATETIME:2020-07-01T00:00:00+01:00[Europe/Lisbon]";
    assert_eq!(value(&e, named), Ok(want.into()));
}

/// rmp #444: a zone name gives a `ZONED_TIME` the offset the zone has at
/// the statement clock, also when the statement's plan is cached, in a
/// subquery and in a filter.
#[test]
fn a_zoned_time_takes_the_offset_of_its_zone_now() {
    let (_d, e) = db();
    rows(&e, "INSERT (:T), (:T)");
    let session = session();
    let time = "ZONED_TIME({\"hour\": 12, \"timezone\": 'Europe/Lisbon'})";
    let at = |text: &str, p: &Params, now: &str| {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(text, &mut tx, &session, p).unwrap();
        c.st.now = now.parse().unwrap();
        let r = collect(&mut c, &mut tx).unwrap();
        annotated(r[0].last().unwrap(), &NoContents)
    };
    let arg = params(Value::string("Europe/Lisbon"));
    for text in [
        format!("RETURN {time} AS x"),
        "RETURN ZONED_TIME({\"hour\": 12, \"timezone\": $p}) AS x".into(),
        format!("MATCH (n:T) RETURN n, VALUE {{ RETURN {time} AS y }} AS x"),
        format!("MATCH (n:T) LET x = {time} FILTER x = {time} RETURN n, x"),
    ] {
        for _ in 0..2 {
            for (now, want) in [
                ("2026-01-15T12:00:00Z", "ZONED TIME:12:00:00+00:00"),
                ("2026-07-15T12:00:00Z", "ZONED TIME:12:00:00+01:00"),
            ] {
                assert_eq!(at(&text, &arg, now), want, "{text} at {now}");
            }
        }
    }
}

/// rmp #446: the difference of a local and a zoned value fails with 22G14
/// in both orders; that of two values of one kind keeps its value.
#[test]
fn a_local_and_a_zoned_time_have_no_difference() {
    let (_d, e) = db();
    let (lt, zt) = ("LOCAL_TIME('10:00')", "ZONED_TIME('10:00+01:00')");
    let (ld, zd) = (
        "LOCAL_DATETIME('2020-01-01T10:00')",
        "ZONED_DATETIME('2020-01-01T10:00+01:00')",
    );
    for (a, b) in [(lt, zt), (zt, lt), (ld, zd), (zd, ld)] {
        for q in ["", " YEAR TO MONTH", " DAY TO SECOND"] {
            let text = format!("DURATION_BETWEEN({a}, {b}){q}");
            assert_eq!(value(&e, &text), Err("22G14".into()), "{text}");
        }
    }
    for (a, b, want) in [
        (lt, "LOCAL_TIME('12:30')", "PT2H30M"),
        (zt, "ZONED_TIME('10:00+00:00')", "PT1H"),
        ("ZONED_TIME('10:00+00:00')", zt, "PT-1H"),
        (ld, "DATE('2020-01-01')", "PT-10H"),
    ] {
        let text = format!("DURATION_BETWEEN({a}, {b})");
        assert_eq!(value(&e, &text), Ok(format!("DURATION:{want}")), "{text}");
    }
}

/// rmp #445: a name that is empty or holds U+0000 is refused with 42000
/// wherever a statement writes one, and stores nothing.
#[test]
fn an_empty_or_nul_name_is_refused() {
    let (_d, e) = db();
    for name in ["``", "\"\"", "`a\\u0000b`", "\"\\u0000\"", "`a\0b`", "@``"] {
        for text in [
            "INSERT (:X {v: 1})",
            "INSERT (:T {X: 1})",
            "INSERT (:T)-[:X]->(:T)",
            "INSERT (:T)-[:R {X: 1}]->(:T)",
            "INSERT (:T&X)",
            "MATCH (n:X) RETURN n",
            "MATCH (n:!X) RETURN n",
            "MATCH (n {X: 1}) RETURN n",
            "MATCH (n) SET n.X = 1",
            "MATCH (n) SET n = {X: 1}",
            "MATCH (n) SET n:X",
            "MATCH (n) REMOVE n.X",
            "MATCH (n) REMOVE n:X",
            "MATCH (n) RETURN n.X AS v",
            "RETURN 1 AS X",
            "RETURN DATE({X: 1}) AS x",
            "CREATE GRAPH X ANY",
            "CREATE SCHEMA /X",
            "CREATE GRAPH g { (:X) }",
            "CREATE GRAPH g { (:A {X STRING}) }",
            "CREATE GRAPH TYPE X { (:A) }",
            "CREATE GRAPH TYPE t { (:A)-[:X]->(:A) }",
        ] {
            let text = text.replace('X', name);
            let err = error(&e, &text);
            assert_eq!(err.code(), "42000", "{text:?}: {err}");
        }
    }
    // The grammar has no delimited name for a variable.
    for text in [
        "INSERT (``:T)",
        "LET `` = 1 RETURN 1 AS x",
        "FOR `` IN [1] RETURN 1 AS x",
        "CALL show_catalog() YIELD name AS `` RETURN 1 AS x",
    ] {
        assert_eq!(error(&e, text).code(), "42001", "{text}");
    }
    assert_eq!(count(&e), 0);
    for name in ["", "a\0b"] {
        for kind in [
            TokenKind::Label,
            TokenKind::EdgeType,
            TokenKind::PropertyKey,
        ] {
            assert_eq!(e.token_id(kind, name), None, "{kind:?} {name:?}");
        }
    }
    // A string with U+0000 or with no character is a value.
    for v in ["", "a\0b"] {
        let v = Value::string(v);
        attempt(&e, "INSERT (:S {v: $p})", &params(v.clone())).unwrap();
        let find = "MATCH (n:S) WHERE n.v = $p RETURN n.v AS v";
        assert_eq!(attempt(&e, find, &params(v.clone())), Ok(vec![vec![v]]));
    }
    assert_eq!(rows(&e, "RETURN 'a\\u0000b' AS v, \"\" AS w").len(), 1);
}

/// rmp #445: no other way creates such a token, among them the creation of
/// an index through the Rust API and an import, which both go through
/// [`Engine::token`]; one that an old database holds is still read.
#[test]
fn an_old_empty_name_is_still_read() -> Result<(), Error> {
    let (_d, e) = db();
    for name in ["", "a\0b"] {
        for kind in [
            TokenKind::Label,
            TokenKind::EdgeType,
            TokenKind::PropertyKey,
        ] {
            assert!(e.token(kind, name).is_err(), "{kind:?} {name:?}");
            e.create_tokens(&[(kind, name.to_owned())])?;
            assert_eq!(e.token_id(kind, name), None);
            let id = e.create_token(kind, name)?;
            assert_eq!(e.token(kind, name)?, id);
        }
    }
    Ok(())
}

/// rmp #447: a path of one node whose variable is bound inserts nothing, so
/// it is refused; a bound variable at the end of an edge is not.
#[test]
fn a_bare_bound_node_in_insert_is_refused() {
    let (_d, e) = db();
    rows(&e, "INSERT (:N)");
    for text in [
        "MATCH (n:N) INSERT (n)",
        "MATCH (n:N) INSERT (n), (:M)",
        "MATCH (n:N) INSERT (n), (n)-[:R]->(:M)",
        "INSERT (a:Z), (a)",
        "INSERT (a)-[:R]->(:M), (a)",
        "INSERT (a:Z) INSERT (a)",
        "INSERT (a), (a)",
        // The variable of an edge names no node.
        "INSERT (:Z)-[r:R]->(:Z), (r)",
        "INSERT (:Z)-[r:R]->(:Z), (r)-[:R]->(:Z)",
        "INSERT (:Z)-[r:R]->(r)",
    ] {
        assert_eq!(error(&e, text).code(), "42000", "{text}");
        assert_eq!(count(&e), 1, "{text}");
    }
    let edges = || rows(&e, "MATCH ()-[r]->() RETURN count(*) AS c")[0][0].clone();
    rows(&e, "MATCH (n:N) INSERT (n)-[:R]->(:M)");
    assert_eq!((count(&e), edges()), (2, Value::Int(1)));
    rows(&e, "INSERT (a:Z), (a)-[:R]->(:M)");
    assert_eq!((count(&e), edges()), (4, Value::Int(2)));
    let r = rows(&e, "MATCH (:N|Z)-[:R]->(m:M) RETURN count(m) AS c");
    assert_eq!(r, [[Value::Int(2)]]);
    rows(&e, "INSERT (a), (b)");
    assert_eq!(count(&e), 6);
}

/// rmp #448: a definition of a `LET` reads only what was bound before it.
#[test]
fn a_let_does_not_read_its_own_definitions() {
    let (_d, e) = db();
    for text in [
        "LET a = 1, b = a RETURN b",
        "LET a = b, b = 1 RETURN a",
        "LET a = a RETURN a",
        "LET VALUE a = 1, b = a + 1 RETURN b",
        "LET a = 1, b = VALUE { RETURN a AS x } RETURN b",
        "LET a = 1, b = EXISTS { MATCH (n) WHERE n.v = a } RETURN b",
    ] {
        assert_eq!(error(&e, text).code(), "42002", "{text}");
    }
    for text in [
        "LET a = 1, a = 2 RETURN a",
        "LET a = 1 LET a = 2, b = a RETURN b",
    ] {
        assert_eq!(error(&e, text).code(), "42000", "{text}");
    }
    for text in [
        "LET a = 1 LET b = a RETURN b",
        "LET a = 1, c = 2 LET b = a, d = c RETURN b",
        "LET a = 1 LET c = 2, b = VALUE { RETURN a AS x } RETURN b",
    ] {
        assert_eq!(rows(&e, text), [[Value::Int(1)]], "{text}");
    }
    // The same in `LET … IN … END` (GE03, rmp #568).
    assert_eq!(
        error(&e, "RETURN LET a = 1, b = a IN b END AS x").code(),
        "42002"
    );
}

/// rmp #449: a decimal integer literal has no leading zero.
#[test]
fn an_integer_literal_with_a_leading_zero_is_refused() {
    let (_d, e) = db();
    for n in ["012", "00", "007", "0_1", "-012"] {
        for text in [
            format!("RETURN {n} AS x"),
            format!("RETURN [1, {n}] AS x"),
            format!("INSERT (:T {{v: {n}}})"),
        ] {
            assert_eq!(error(&e, &text).code(), "42001", "{text}");
        }
    }
    for text in [
        "RETURN 1 AS x LIMIT 01",
        "RETURN 1 AS x OFFSET 00",
        "MATCH (a)-[:R]->{01,2}(b) RETURN a",
        "MATCH (a)-[:R]->{1,02}(b) RETURN a",
    ] {
        assert_eq!(error(&e, text).code(), "42001", "{text}");
    }
    assert_eq!(count(&e), 0);
    for (n, want) in [("0", 0), ("-0", 0), ("10", 10), ("1_0", 10)] {
        let r = rows(&e, &format!("RETURN {n} AS x"));
        assert_eq!(r, [[Value::Int(want)]], "{n}");
    }
    for (n, want) in [
        ("0e0", 0.0),
        ("0.5e0", 0.5),
        ("00.5e0", 0.5),
        ("01e2", 100.0),
    ] {
        let r = rows(&e, &format!("RETURN {n} AS x"));
        assert_eq!(r, [[Value::Float(want)]], "{n}");
    }
    // The first digit of the other forms may be zero (GL01 to GL07, rmp #545
    // and #561).
    for (n, want) in [
        ("0x1F", "INTEGER:31"),
        ("0o17", "INTEGER:15"),
        ("0b11", "INTEGER:3"),
        ("0.5", "DECIMAL:0.5"),
        ("00.5", "DECIMAL:0.5"),
        ("01.5", "DECIMAL:1.5"),
        ("01m", "DECIMAL:1"),
        ("01d", "FLOAT:1.0"),
    ] {
        assert_eq!(value(&e, n), Ok(want.into()), "{n}");
    }
}

/// rmp #471: the count of changed properties is Neo4j's. Each count was
/// measured on Neo4j 2026.09.0 (2026-12-23), not taken from lpg, except
/// that of `{x: 1, y: NULL}`: Neo4j counts 4 there, the null included, and
/// lpg the changed properties only (rmp #470).
#[test]
fn the_changed_properties_are_counted_as_neo4j_counts_them() {
    let node = "MATCH (n:P)";
    let edge = "MATCH ()-[n:R]->()";
    for (find, change, want) in [
        (node, "REMOVE n.name", 1),
        (node, "REMOVE n.absent", 0),
        (node, "REMOVE n.name, n.v", 2),
        (node, "REMOVE n.name, n.name", 1),
        (node, "SET n.v = 2", 1),
        (node, "SET n.v = 1", 1),
        (node, "SET n.v = NULL", 1),
        (node, "SET n.absent = NULL", 0),
        (node, "SET n.v = 2, n.name = 'b'", 2),
        (node, "SET n = {x: 1}", 3),
        (node, "SET n = {v: 1}", 2),
        (node, "SET n = {}", 2),
        (node, "SET n = {x: 1, y: NULL}", 3),
        (node, "SET n = {v: NULL}", 2),
        (node, "SET n.v = 2 REMOVE n.v", 2),
        (node, "SET n.v = 2 REMOVE n.name", 2),
        (edge, "SET n.w = 5 REMOVE n.w", 2),
        (edge, "REMOVE n.w", 1),
        (edge, "REMOVE n.absent", 0),
        (edge, "SET n = {}", 1),
    ] {
        let (_d, e) = db();
        let insert = "INSERT (:P&Q {name: 'a', v: 1})-[:R {w: 1}]->(:P2)";
        attempt(&e, insert, &Params::new()).unwrap();
        let text = format!("{find} {change}");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(&text, &mut tx, &session(), &Params::new()).unwrap();
        collect(&mut c, &mut tx).unwrap();
        assert_eq!(c.counters().properties_set, want, "{text}");
        tx.commit().unwrap();
    }
}

/// rmp #475: an inserted node adds its distinct labels. Each count was
/// measured on Neo4j 2026.09.0 (2026-12-23), not taken from lpg.
#[test]
fn the_labels_of_inserted_nodes_are_counted_as_neo4j_counts_them() {
    for (text, want) in [
        ("INSERT (:A), (:A&B), ()", 3),
        ("INSERT (:A&A)", 1),
        ("INSERT ()", 0),
        ("INSERT (:A&B)-[:R]->(:A)", 3),
        ("FOR i IN [1, 2] INSERT (:A)", 2),
    ] {
        let (_d, e) = db();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
        collect(&mut c, &mut tx).unwrap();
        assert_eq!(c.counters().labels_added, want, "{text}");
        tx.commit().unwrap();
    }
}

/// rmp #650: a name that the statement itself creates is the same name in
/// its later parts. Each statement runs on a new database, whose token table
/// has none of the names; `REMOVE` did nothing there.
#[test]
fn a_name_that_the_statement_creates_is_known_to_its_later_parts() {
    let elements = "MATCH (n) OPTIONAL MATCH (n)-[e]->() \
                    RETURN n IS LABELED New OR n IS LABELED B AS l, n.k AS k, e.k AS ek";
    let (f, null) = (Value::Bool(false), Value::Null);
    for write in [
        "INSERT (n) SET n:New REMOVE n:New",
        "INSERT (n) SET n IS New REMOVE n IS New",
        "INSERT (n:New) REMOVE n:New",
        "INSERT (n:New&B) REMOVE n:New, n:B",
        "INSERT (n) SET n.k = 1 REMOVE n.k",
        "INSERT (n {k: 1}) REMOVE n.k",
        "INSERT (n) SET n = {k: 1} REMOVE n.k",
        "INSERT (n)-[e:T]->(n) SET e.k = 1 REMOVE e.k",
        "INSERT (n)-[e:T {k: 1}]->(n) REMOVE e.k",
        "INSERT (n:New {k: 1}) RETURN n NEXT REMOVE n:New, n.k",
        "INSERT (:New {k: 1}) NEXT MATCH (n:New WHERE n.k = 1) REMOVE n:New, n.k",
    ] {
        let (_d, e) = db();
        attempt(&e, write, &Params::new()).unwrap_or_else(|c| panic!("{write}: {c}"));
        let want = vec![vec![f.clone(), null.clone(), null.clone()]];
        assert_eq!(rows(&e, elements), want, "{write}");
    }
    for (read, want) in [
        ("INSERT (:New) NEXT MATCH (n:New) RETURN count(*) AS c", 1),
        ("INSERT (:New) NEXT MATCH (n:!New) RETURN count(*) AS c", 0),
        ("INSERT (n {k: 7}) RETURN n.k AS c", 7),
        (
            "INSERT (n {k: 7}) RETURN n NEXT MATCH (m WHERE m.k = 7) RETURN count(m) AS c",
            1,
        ),
        (
            "INSERT ()-[:T]->() NEXT MATCH ()-[e:T]->() RETURN count(*) AS c",
            1,
        ),
        (
            "INSERT ()-[:T]->()-[:T]->() NEXT MATCH ()-[:T]->{2}() RETURN count(*) AS c",
            1,
        ),
        (
            "INSERT ()-[:T]->() NEXT MATCH ANY SHORTEST ()-[:T]->+() RETURN count(*) AS c",
            1,
        ),
        (
            "INSERT ()-[:T]->() NEXT MATCH ()-/T/->() RETURN count(*) AS c",
            1,
        ),
        (
            "INSERT ()~[:T]~() NEXT MATCH ()~[:T]~() RETURN count(*) AS c",
            2,
        ),
    ] {
        let (_d, e) = db();
        let got = attempt(&e, read, &Params::new());
        assert_eq!(got, Ok(vec![vec![Value::Int(want)]]), "{read}");
    }
}

/// Reads of the names of [`NEW_NAMES`], each with one sorted result.
const READS_OF_NEW_NAMES: &[&str] = &[
    "MATCH (n:New) RETURN n.k AS c ORDER BY c",
    "MATCH (n:!New) RETURN n.k AS c ORDER BY c",
    "MATCH (n:New|Other) RETURN n.k AS c ORDER BY c",
    "MATCH (n:New&Other) RETURN n.k AS c ORDER BY c",
    "MATCH (n:New&!Other) RETURN n.k AS c ORDER BY c",
    "MATCH (n:%) RETURN n.k AS c ORDER BY c",
    "MATCH (n:!%) RETURN n.k AS c ORDER BY c",
    "MATCH (n) RETURN n.k AS k, n IS LABELED New AS l, n IS NOT LABELED Other AS o ORDER BY k",
    "MATCH (n) WHERE n.k IS NULL RETURN count(*) AS c",
    "MATCH (n) RETURN n.k AS k, PROPERTY_EXISTS(n, k) AS p, PROPERTY_EXISTS(n, w) AS w ORDER BY k",
    "MATCH (n {k: 2}) RETURN count(*) AS c",
    "MATCH (n:New WHERE n.k > 1) RETURN n.k AS c",
    "MATCH (n) FILTER n.k >= 2 RETURN n.k AS c ORDER BY c",
    "MATCH (n) RETURN max(n.k) AS m, count(n.none) AS c",
    "MATCH (n) RETURN n.k AS k, count(*) AS c GROUP BY k ORDER BY k",
    "MATCH ()-[e:T]->() RETURN e.w AS c ORDER BY c",
    "MATCH ()-[e:!T]-() RETURN e.w AS c ORDER BY c",
    "MATCH ()-[e:T|U]-() RETURN e.w AS c ORDER BY c",
    "MATCH ()-[e:T&U]-() RETURN count(*) AS c",
    "MATCH ()-[e WHERE e.w = 2]->() RETURN count(*) AS c",
    "MATCH ()-[e:T {w: 1}]->(m:Other) RETURN m.k AS c",
    "MATCH ()~[e:U]~(n:New) RETURN n.k AS c",
    "MATCH (a)-[e]-(b) WHERE e IS LABELED U RETURN count(*) AS c",
    "MATCH (a:New)-[:T]->(b:Other)-[:T]->(c:!New) RETURN a.k + b.k + c.k AS c",
    "MATCH (a:New)-[:T]->{1,2}(b) RETURN a.k AS a, b.k AS b ORDER BY a, b",
    "MATCH ((x:New)-[e:T WHERE e.w > 0]->(y)){1,3} RETURN count(*) AS c",
    "MATCH (a)-[:T|U]-{1,2}(b) RETURN count(*) AS c",
    "MATCH TRAIL (a {k: 1})-[:!U]-*(b) RETURN count(*) AS c",
    "MATCH p = ANY SHORTEST (a:New)-[:T]->+(b) RETURN PATH_LENGTH(p) AS c ORDER BY c",
    "MATCH ALL SHORTEST (a:New)-[:T]->*(b:!New) RETURN a.k AS c ORDER BY c",
    "MATCH SHORTEST 2 (a {k: 1})-[:T|U]-+(b {k: 3}) RETURN count(*) AS c",
    "MATCH ((a)-[:T]->(b) | (a)~[:U]~(b)) RETURN count(*) AS c",
    "MATCH ((a)-[:T]->(b) |+| (a)-[:T]->(b:Other)) RETURN count(*) AS c",
    "MATCH (a)-/T/->(b) RETURN count(*) AS c",
    "MATCH (a)-/!T/-(b) RETURN count(*) AS c",
    "MATCH (n) WHERE EXISTS { MATCH (n)-[:T]->(:Other) } RETURN n.k AS c",
    "MATCH (n) WHERE NOT EXISTS { MATCH (n)-[:T]->() } RETURN n.k AS c",
    "RETURN VALUE { MATCH (m:New) RETURN sum(m.k) } AS c",
    "MATCH (n) CALL (n) { MATCH (n)-[:T]->(m:!New) RETURN m.k AS k } RETURN k",
    "MATCH (n:Other) OPTIONAL MATCH (n)-[:U]-(m:New) RETURN n.k AS n, m.k AS m",
    "MATCH (n:New) RETURN COLLECT_LIST(n) AS l NEXT FOR x IN l RETURN x.k AS c ORDER BY c",
    "MATCH (n:New) RETURN n NEXT MATCH (n)-[:T]->(m) RETURN m.k AS c ORDER BY c",
    "MATCH (n:New) RETURN n.k AS c UNION ALL MATCH (n:!New) RETURN n.k AS c",
    "MATCH (n:%) RETURN n.k AS c EXCEPT MATCH (n:Other) RETURN n.k AS c",
    "CALL gds.degree.stream({nodeLabels: ['New'], relationshipTypes: ['T']}) \
     YIELD nodeId, score RETURN sum(score) AS c",
];

/// Statements that create the graph of [`READS_OF_NEW_NAMES`] in several ways.
const NEW_NAMES: &[&str] = &[
    "INSERT (a:New {k: 1})-[:T {w: 1}]->(b:New&Other {k: 2})-[:T {w: 2}]->(c {k: 3}), \
     (a)~[:U {w: 3}]~(c)",
    "INSERT (a)-[e:T]->(b)-[f:T]->(c), (a)~[g:U]~(c) \
     SET a:New, b:New, b:Other, a.k = 1, b = {k: 2}, c.k = 3, e.w = 1, f = {w: 2}, g.w = 3",
];

/// The rows of `text` in `tx`, or the error's GQLSTATUS.
fn answer(tx: &mut crate::tx::Transaction, text: &str) -> Result<Vec<Vec<Value>>, String> {
    // A point enters only as a parameter.
    let at = Point::new(Srid::Cartesian2D, &[1.0, 1.0]).unwrap();
    rows_in(tx, text, &params(Value::Point(Box::new(at)))).map_err(|e| format!("{}: {e}", e.code()))
}

/// The answer of `text` in a transaction of its own, committed if it succeeds.
fn alone(e: &Engine, text: &str) -> Result<Vec<Vec<Value>>, String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = answer(&mut tx, text);
    if r.is_ok() {
        tx.commit().unwrap();
    }
    r
}

/// rmp #650: a read gives the same rows whether the database knew its names
/// before the statement, or before the transaction, that created them. The
/// reference is a database that held them all when the read was bound.
#[test]
fn a_read_of_a_name_that_was_new_when_it_was_bound_gives_the_same_rows() {
    let known = db();
    alone(&known.1, NEW_NAMES[0]).unwrap();
    let empty = db();
    alone(&empty.1, NEW_NAMES[0]).unwrap();
    alone(&empty.1, "MATCH (n) DETACH DELETE n").unwrap();
    let mut wrong = Vec::new();
    let mut is = |how: &str, got, want: &Result<_, String>| {
        if got != *want {
            wrong.push(format!("{how}\n  got  {got:?}\n  want {want:?}"));
        }
    };
    for read in READS_OF_NEW_NAMES {
        let want = alone(&known.1, read);
        assert!(want.is_ok(), "{read}: {want:?}");
        for write in NEW_NAMES {
            // In one statement.
            let text = format!("{write} NEXT {read}");
            let (_d, e) = db();
            is(&text, alone(&e, &text), &want);
            // In one transaction, whose first run of the read may be cached;
            // then rolled back, and again.
            let (_d, e) = db();
            let before = alone(&empty.1, read);
            // An algorithm refuses a name that the database does not hold.
            let refused = read.contains("gds.");
            for run in 0..3 {
                let how = |at: &str| format!("run {run}, {at} `{write}`: {read}");
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                if !refused {
                    is(&how("before"), answer(&mut tx, read), &before);
                }
                answer(&mut tx, write).unwrap();
                is(&how("after"), answer(&mut tx, read), &want);
                if run < 2 {
                    tx.abort();
                } else {
                    tx.commit().unwrap();
                }
            }
            is(&format!("committed: {read}"), alone(&e, read), &want);
        }
        // In a graph that the same program creates.
        let one = ["NEXT", "UNION", "EXCEPT"]
            .iter()
            .all(|w| !read.contains(w));
        if one && read.starts_with("MATCH") {
            let g = "NEXT USE /public/g";
            let text = format!("CREATE GRAPH /public/g ANY {g} {} {g} {read}", NEW_NAMES[0]);
            let (_d, e) = db();
            is(&text, alone(&e, &text), &want);
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

/// rmp #650: a program that writes gives the same rows and leaves the same
/// graph in a new database and in one that knew all its names.
#[test]
fn a_program_that_writes_new_names_does_what_it_does_with_known_ones() {
    let state = "MATCH (n) OPTIONAL MATCH (n)-[e]->(m) \
                 RETURN n IS LABELED New AS a, n IS LABELED B AS b, n.k AS k, n.j AS j, \
                        e IS LABELED T AS t, e.w AS w, m.k AS m ORDER BY k, j, w, m, a, b";
    let mut wrong = Vec::new();
    for text in [
        "INSERT (n) SET n:New, n.k = 1 NEXT MATCH (n:New) SET n.k = n.k + 1, n:B REMOVE n:New",
        "INSERT (n {k: 1}) SET n = {j: n.k}",
        "INSERT (n {k: 1}) SET n = {} RETURN n.k AS k",
        "INSERT (n {k: 1}) SET n.k = NULL RETURN n.k AS k",
        "INSERT (a:New {k: 1})-[:T]->(b:B) NEXT MATCH (:New)-[e:T]->(b:B) DELETE e, b",
        "INSERT (:New {k: 1}), (:B {k: 2}) NEXT MATCH (n:!New) DETACH DELETE n",
        "INSERT (:New {k: 1})-[:T]->() NEXT MATCH (n WHERE EXISTS {(n)-[:T]->()}) DETACH DELETE n",
        "FOR i IN [1, 2, 3] INSERT (:New {k: i}) NEXT MATCH (m:New WHERE m.k < 3) DELETE m",
        "FOR i IN [1, 2, 3] CALL (i) { MATCH (m:New) RETURN count(*) AS c \
         NEXT INSERT (:New {k: c}) RETURN c AS d } RETURN sum(d) AS s",
        "FOR i IN [1, 2, 3] CALL (i) { \
         RETURN VALUE { MATCH (m:New) RETURN count(*) } AS c NEXT INSERT (:New {k: c}) \
         RETURN c AS d } RETURN sum(d) AS s",
        "FOR i IN [1, 2, 3] CALL (i) { OPTIONAL MATCH (m:New WHERE m.k = i - 1) REMOVE m:New, m.k \
         INSERT (:New&B {k: i}) }",
        "FOR i IN [1, 2, 3] CALL (i) { OPTIONAL MATCH (m) SET m.j = i INSERT (:New {k: i}) }",
        "FOR i IN [1, 2] CALL (i) { OPTIONAL MATCH ()-[e:T]->() DELETE e INSERT (:New {k: i})-[:T {w: i}]->() }",
        "INSERT (a:New {k: 1}), (b:B {k: 2}) NEXT MATCH (a:New), (b:B) INSERT (a)-[:T {w: a.k}]->(b) \
         NEXT MATCH ()-[e:T]->() SET e.w = e.w + 1 REMOVE e.k",
        "INSERT (n:New {k: 1}) RETURN n AS x NEXT FOR y IN [x] SET y:B, y.j = y.k REMOVE y:New",
        "INSERT (n:New {k: 1}) RETURN n NEXT CALL (n) { REMOVE n:New, n.k SET n:B }",
        "INSERT (n:New) REMOVE n:New SET n:New REMOVE n:New",
        "INSERT (n:New {k: 1}) NEXT OPTIONAL MATCH (m:B) REMOVE m:New, m.k",
    ] {
        let (_d, new) = db();
        let (_d, known) = db();
        for (kind, name) in [
            (TokenKind::Label, "New"),
            (TokenKind::Label, "B"),
            (TokenKind::EdgeType, "T"),
            (TokenKind::PropertyKey, "k"),
            (TokenKind::PropertyKey, "j"),
            (TokenKind::PropertyKey, "w"),
        ] {
            known.token(kind, name).unwrap();
        }
        let [got, want] = [&new, &known].map(|e| (alone(e, text), alone(e, state)));
        assert!(want.0.is_ok(), "{text}: {want:?}");
        if got != want {
            wrong.push(format!("{text}\n  got  {got:?}\n  want {want:?}"));
        }
        println!("{text}\n  {want:?}");
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

/// A plan that seeks an index is not used where the transaction dropped the
/// index, and one made without the index serves neither after a rollback.
#[test]
fn a_plan_follows_an_index_dropped_and_restored_in_a_transaction() {
    use crate::catalog::DEFAULT_GRAPH_ID;
    use crate::index::{Entity, SchemaKind};
    let (_d, e) = db();
    let q = "MATCH (n:P WHERE n.k = 2) RETURN n.j AS j ORDER BY j";
    let ints = |l: &[i64]| -> Vec<Vec<Value>> { l.iter().map(|i| vec![Value::Int(*i)]).collect() };
    assert_eq!(rows(&e, q), ints(&[]));
    rows(
        &e,
        "INSERT (:P {k: 1, j: 1}), (:P {k: 2, j: 2}), (:P {j: 3})",
    );
    let label = e.token(TokenKind::Label, "P").unwrap();
    let key = e.token(TokenKind::PropertyKey, "k").unwrap();
    let ix = e
        .create_index(
            DEFAULT_GRAPH_ID,
            SchemaKind::Range,
            Entity::Node,
            label,
            &[key],
        )
        .unwrap();
    e.wait_index(ix).unwrap();
    for _ in 0..2 {
        assert_eq!(rows(&e, q), ints(&[2]), "by the index");
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert_eq!(answer(&mut tx, q), Ok(ints(&[2])));
        assert!(tx.drop_schema(DEFAULT_GRAPH_ID, ix).unwrap());
        answer(&mut tx, "INSERT (:P {k: 2, j: 4})").unwrap();
        assert_eq!(answer(&mut tx, q), Ok(ints(&[2, 4])), "without the index");
        tx.abort();
        assert_eq!(rows(&e, q), ints(&[2]), "after the rollback");
    }
    // A plan that was made before the commit of the drop.
    let mut old = e.begin(Isolation::Snapshot).unwrap();
    assert_eq!(answer(&mut old, q), Ok(ints(&[2])));
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.drop_schema(DEFAULT_GRAPH_ID, ix).unwrap());
    tx.commit().unwrap();
    rows(&e, "INSERT (:P {k: 2, j: 5})");
    assert_eq!(answer(&mut old, q), Ok(ints(&[2])), "an older snapshot");
    assert_eq!(rows(&e, q), ints(&[2, 5]), "after the drop");
}

/// A name of the catalog means the object that has it when the statement
/// runs: a graph dropped and created again, in one transaction or in several,
/// and one whose creation was rolled back.
#[test]
fn a_plan_follows_the_graph_that_has_the_name() {
    let (_d, e) = db();
    let q = "USE /public/g MATCH (n:N) RETURN count(*) AS c";
    let c = |n| Ok(vec![vec![Value::Int(n)]]);
    let missing = |r: Result<Vec<Vec<Value>>, String>| assert!(r.unwrap_err().starts_with("42002"));
    missing(alone(&e, q));
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    answer(&mut tx, "CREATE GRAPH /public/g ANY").unwrap();
    answer(&mut tx, "USE /public/g INSERT (:N)").unwrap();
    assert_eq!(answer(&mut tx, q), c(1));
    tx.abort();
    missing(alone(&e, q));
    alone(&e, "CREATE GRAPH /public/g ANY").unwrap();
    assert_eq!(alone(&e, q), c(0));
    alone(&e, "USE /public/g INSERT (:N), (:N)").unwrap();
    for _ in 0..2 {
        assert_eq!(alone(&e, q), c(2));
    }
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(answer(&mut tx, q), c(2));
    answer(&mut tx, "DROP GRAPH /public/g").unwrap();
    answer(&mut tx, "CREATE GRAPH /public/g { (:N) }").unwrap();
    assert_eq!(answer(&mut tx, q), c(0));
    answer(&mut tx, "USE /public/g INSERT (:N), (:N), (:N)").unwrap();
    assert_eq!(answer(&mut tx, q), c(3));
    tx.abort();
    assert_eq!(alone(&e, q), c(2), "after the rollback");
    alone(&e, "CREATE OR REPLACE GRAPH /public/g { (:M) }").unwrap();
    assert_eq!(alone(&e, q), c(0));
    let insert = alone(&e, "USE /public/g INSERT (:N)");
    assert!(insert.unwrap_err().starts_with("G2000"), "the new type");
}

/// Two transactions that each read what the other writes do not both commit,
/// also when no name of the reads was in the database when they were bound.
#[test]
fn a_read_of_an_unknown_name_conflicts_with_its_first_element() {
    let one = Ok(vec![vec![Value::Int(0)]]);
    for (read, write) in [
        ("MATCH (n:New) RETURN count(*) AS c", "INSERT (:New)"),
        (
            "MATCH (n:Old&New) RETURN count(*) AS c",
            "MATCH (n:Old) SET n:New",
        ),
        ("MATCH (n {k: 1}) RETURN count(*) AS c", "INSERT ({k: 1})"),
        (
            "MATCH (n:Old {k: 1}) RETURN count(*) AS c",
            "MATCH (n:Old) SET n.k = 1",
        ),
        (
            "MATCH ()-[e:T]->() RETURN count(*) AS c",
            "MATCH (n:Old) INSERT (n)-[:T]->(n)",
        ),
        (
            "MATCH (n:Old) WHERE EXISTS { MATCH (n)-[:T]->{1,2}() } RETURN count(*) AS c",
            "MATCH (n:Old) INSERT (n)-[:T]->(n)",
        ),
        (
            "MATCH p = ANY SHORTEST (n:Old)-[:T]->+() RETURN count(*) AS c",
            "MATCH (n:Old) INSERT (n)-[:T]->(n)",
        ),
        (
            "MATCH (n)-/T/->() RETURN count(*) AS c",
            "MATCH (n:Old) INSERT (n)-[:T]->(n)",
        ),
        (
            "CALL point.nodesWithinDistance('New', 'loc', $p, 1.0) \
             YIELD node RETURN count(*) AS c",
            "INSERT (:New {loc: $p})",
        ),
    ] {
        // The first read compiles, the second one takes the cached plan.
        for cached in [false, true] {
            let (_d, e) = db();
            rows(&e, "INSERT (:Old), (:Mark {m: 0})");
            if cached {
                assert_eq!(alone(&e, read), one, "{read}");
            }
            let mut a = e.begin(Isolation::Serializable).unwrap();
            let mut b = e.begin(Isolation::Serializable).unwrap();
            assert_eq!(answer(&mut a, read), one, "{read}");
            answer(&mut b, "MATCH (m:Mark) RETURN m.m AS m").unwrap();
            let end = |mut tx: crate::tx::Transaction, text| {
                answer(&mut tx, text)?;
                tx.commit().map(drop).map_err(|e| format!("commit: {e}"))
            };
            let first = end(b, write);
            let second = end(a, "MATCH (m:Mark) SET m.m = 1");
            assert_eq!(first, Ok(()), "{read} (cached: {cached})");
            let e = second.unwrap_err();
            assert!(
                e.contains("could not be serialized"),
                "{read} (cached: {cached}): {e}"
            );
        }
    }
}

/// What a cached plan does not hold is what the database has when it runs: a
/// constraint created later, the graph that a parameter names, and the names
/// of another graph.
#[test]
fn a_cached_plan_meets_later_constraints_and_the_graph_of_a_parameter() {
    use crate::catalog::DEFAULT_GRAPH_ID;
    use crate::index::{Entity, SchemaKind};
    let (_d, e) = db();
    let int = |n| Ok(vec![vec![Value::Int(n)]]);
    alone(&e, "CREATE GRAPH /public/g ANY").unwrap();
    alone(&e, "CREATE GRAPH /public/h ANY").unwrap();
    // The names are new to the database, and only the graph written has them.
    let text = "USE /public/g INSERT (:New {k: 1}) \
                NEXT USE CURRENT_GRAPH MATCH (n:New) RETURN count(*) AS c";
    assert_eq!(alone(&e, text), int(0));
    let q = "USE $$p MATCH (n:New {k: 1}) RETURN count(*) AS c";
    for _ in 0..2 {
        assert_eq!(attempt(&e, q, &params(Value::string("/public/g"))), int(1));
        assert_eq!(attempt(&e, q, &params(Value::string("/public/h"))), int(0));
    }
    let insert = "INSERT (:U {v: 1})";
    alone(&e, insert).unwrap();
    alone(&e, insert).unwrap();
    alone(&e, "MATCH (u:U) DELETE u").unwrap();
    let u = e.token(TokenKind::Label, "U").unwrap();
    let v = e.token(TokenKind::PropertyKey, "v").unwrap();
    e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, u, &[v])
        .unwrap();
    alone(&e, insert).unwrap();
    assert!(alone(&e, insert).is_err(), "the constraint holds");
    assert_eq!(alone(&e, "MATCH (u:U {v: 1}) RETURN count(*) AS c"), int(1));
}

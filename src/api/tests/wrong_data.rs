//! Validation of wrong data: values of the wrong type or outside the
//! domain of an operation, references that do not exist, and writes that
//! break a rule. Every refused statement must fail with its condition and
//! leave the store as it was before the statement.
//!
//! The cases are the ones that matter of a comparison of 1636 statements
//! with Neo4j 2026.09.0 (behaviour only) made on commit `9e8bedd`. The
//! accepted forms beside them prove that a refusal is not too wide. The
//! defects that the comparison found have their tests with their fixes.

use std::path::{Path, PathBuf};

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{ConstraintKind, Entity, ExportScope, Format, PropertyType, TypeSpec};

/// A statement with its parameters, and the GQLSTATUS code it raises.
type Case<'a> = (&'a str, &'a [(&'a str, Value)], &'a str);

/// The graph as text: labels, properties and edges, in export order.
async fn state(s: &Session, dir: &Path) -> String {
    const FILE: &str = "state.jsonl";
    let graph = ExportScope::Graph("/public/lpg".to_string());
    s.export(graph, Format::JsonLines, dir, &[FILE])
        .await
        .expect("export");
    let path = dir.join(FILE);
    let text = std::fs::read_to_string(&path).expect("read the export");
    std::fs::remove_file(path).expect("delete the export");
    text
}

/// Asserts that each case, on a graph that holds the data of `setup`,
/// raises its code and changes nothing.
async fn refused(s: &Session, dir: &Path, setup: &str, cases: &[Case<'_>]) {
    rows(s, "MATCH (n) DETACH DELETE n").await;
    if !setup.is_empty() {
        rows(s, setup).await;
    }
    let before = state(s, dir).await;
    let mut wrong = Vec::new();
    for (gql, params, code) in cases {
        let params: Parameters = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        match rows_with(s, gql, params.clone()).await {
            Err(e) if e.code() == *code => {}
            Err(e) => wrong.push(format!("{gql} {params:?}: expected {code}, got {e}")),
            Ok(r) => wrong.push(format!("{gql} {params:?}: expected {code}, got {r:?}")),
        }
        assert_eq!(
            state(s, dir).await,
            before,
            "{gql} {params:?} changed the store"
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A database with one session, and a directory for its exports. The
/// codes under test must not give way to 51N72, so no memory reservation
/// is refused at random and the cap is not extreme.
async fn open(ctx: &mut crate::test_support::TestContext) -> (Database, Session, PathBuf) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let db = ctx.new_database().await;
    let s = session(&db, OWNER).await;
    let dir = ctx.temp_dir().join("wrong-data");
    std::fs::create_dir_all(&dir).expect("the export directory");
    (db, s, dir)
}

fn list(items: Vec<Value>) -> Value {
    Value::List(items.into())
}

/// One value of each kind that is not a number, a string or a Boolean.
fn structures() -> [Value; 2] {
    [
        list(vec![Value::Int(1)]),
        Value::Record(vec![("a".into(), Value::Int(1))].into()),
    ]
}

lpg_test! {
    /// Arithmetic takes numbers, the Boolean operators Booleans, and the
    /// string and list functions their own type; NULL gives NULL.
    async fn an_operand_of_the_wrong_type_is_refused(ctx) {
        let (db, s, dir) = open(ctx).await;
        let [l, r] = structures();
        let one = Value::Int(1);
        let half = Value::Float(0.5);
        let text = string("1");
        let yes = Value::Bool(true);

        let mut cases: Vec<(String, Vec<(&str, Value)>)> = Vec::new();
        let mut pair = |op: &str, good: &Value, bad: &Value| {
            let gql = format!("RETURN $a {op} $b AS x");
            cases.push((gql.clone(), vec![("a", good.clone()), ("b", bad.clone())]));
            cases.push((gql, vec![("a", bad.clone()), ("b", good.clone())]));
        };
        for bad in [&text, &yes, &l, &r] {
            for op in ["+", "-", "*", "/"] {
                pair(op, &one, bad);
                pair(op, &half, bad);
            }
        }
        for bad in [&one, &half, &text, &l, &r] {
            // The operand that decides nothing alone, so both are read.
            pair("AND", &yes, bad);
            pair("OR", &Value::Bool(false), bad);
        }
        for bad in [&one, &yes, &l, &r] {
            pair("||", &text, bad);
        }
        let mut unary = |gql: &str, bad: &[&Value]| {
            for v in bad {
                cases.push((gql.to_string(), vec![("a", (*v).clone())]));
            }
        };
        unary("RETURN NOT $a AS x", &[&one, &half, &text, &l, &r]);
        unary("RETURN -$a AS x", &[&text, &yes, &l, &r]);
        for f in ["UPPER", "LOWER", "CHAR_LENGTH", "TRIM", "NORMALIZE"] {
            unary(&format!("RETURN {f}($a) AS x"), &[&one, &half, &yes, &l, &r]);
        }
        unary("RETURN SIZE($a) AS x", &[&one, &half, &yes, &text, &r]);
        unary("RETURN PATH_LENGTH($a) AS x", &[&one, &yes, &text, &l, &r]);
        unary("RETURN ELEMENTS($a) AS x", &[&one, &yes, &text, &l, &r]);
        unary("RETURN $a.b AS x", &[&one, &half, &yes, &text, &l]);
        unary("FOR i IN $a RETURN i AS x", &[&one, &half, &yes, &text, &r]);
        unary("FOR i IN [$a] RETURN SUM(i) AS x", &[&text, &yes, &l, &r]);
        unary("FOR i IN [$a] RETURN AVG(i) AS x", &[&text, &yes, &l, &r]);
        // A condition is a Boolean: no number or string stands for one.
        unary("FILTER $a RETURN 1 AS x", &[&one, &half, &text, &l, &r]);
        unary("MATCH (n) WHERE $a RETURN 1 AS x", &[&one, &half, &text, &l, &r]);
        unary(
            "RETURN EXISTS { MATCH (n) WHERE $a } AS x",
            &[&one, &half, &text, &l, &r],
        );
        let cases: Vec<Case<'_>> = cases
            .iter()
            .map(|(q, p)| (q.as_str(), p.as_slice(), "22G03"))
            .collect();
        refused(&s, &dir, "INSERT (:T)", &cases).await;

        for gql in [
            "RETURN 1 + $a AS x",
            "RETURN TRUE AND $a AS x",
            "RETURN 'a' || $a AS x",
            "RETURN UPPER($a) AS x",
            "RETURN SIZE($a) AS x",
            "RETURN $a.b AS x",
        ] {
            let got = rows_with(&s, gql, param("a", Value::Null)).await.unwrap();
            assert_eq!(got, [[Value::Null]], "{gql}");
        }
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Results that `INT64` and `FLOAT64` cannot hold, and arguments
    /// outside the domain of a function.
    async fn a_value_outside_its_domain_is_refused(ctx) {
        let (db, s, dir) = open(ctx).await;
        let max = [("p", Value::Int(i64::MAX))];
        let min = [("p", Value::Int(i64::MIN))];
        let huge = [("p", Value::Float(f64::MAX))];
        let nan = [("p", Value::Float(f64::NAN))];
        let neg = [("p", Value::Int(-1))];
        let cases: &[Case<'_>] = &[
            ("RETURN $p + 1 AS x", &max, "22003"),
            ("RETURN $p - 1 AS x", &min, "22003"),
            ("RETURN $p * 2 AS x", &max, "22003"),
            ("RETURN $p / -1 AS x", &min, "22003"),
            ("RETURN -$p AS x", &min, "22003"),
            (
                "RETURN 115792089237316195423570985008687907853269984665640564039457584007913129639936 AS x",
                &[],
                "22003",
            ),
            ("RETURN 1e309 AS x", &[], "22003"),
            ("RETURN 1 / 0 AS x", &[], "22012"),
            ("RETURN DURATION 'P1D' / 0 AS x", &[], "22012"),
            ("RETURN LEFT('abc', $p) AS x", &neg, "22011"),
            ("RETURN RIGHT('abc', $p) AS x", &neg, "22011"),
            ("RETURN TRIM([1, 2], $p) AS x", &neg, "22G0C"),
            ("RETURN DATE '2021-02-29' AS x", &[], "22007"),
            ("RETURN DATE '2020-13-01' AS x", &[], "22007"),
            ("RETURN TIME '24:00:00' AS x", &[], "22007"),
            ("RETURN DURATION 'P' AS x", &[], "22G0H"),
            (r#"RETURN DATE({"year": 2021, "month": 2, "day": 29}) AS x"#, &[], "22G06"),
            (r#"RETURN DATE({"year": 2020, "month": 1, "day": 1, "hour": 1}) AS x"#, &[], "22G05"),
            (r#"RETURN DATE({"year": 2020, "foo": 1}) AS x"#, &[], "22G05"),
            (r#"RETURN DURATION({"years": 1, "day": 1}) AS x"#, &[], "22G07"),
            (r#"RETURN DURATION({"years": NULL}) AS x"#, &[], "22G07"),
            ("RETURN DATE '9999-12-31' + DURATION 'P1D' AS x", &[], "22008"),
            (r#"RETURN DURATION({"days": 9223372036854775807}) AS x"#, &[], "22015"),
            (
                "RETURN DURATION_BETWEEN(DATE '2020-01-01', LOCAL_TIME('10:00')) AS x",
                &[],
                "22G14",
            ),
            ("CALL point(1e0, 2e0, NULL, 1234) YIELD point RETURN point", &[], "22N11"),
            ("CALL point(1e0, 2e0, NULL, 9157) YIELD point RETURN point", &[], "22N11"),
            ("CALL point('1', 2e0, NULL, 7203) YIELD point RETURN point", &[], "22G03"),
        ];
        refused(&s, &dir, "", cases).await;
        for (gql, x) in [
            ("RETURN 9223372036854775806 + 1 AS x", i64::MAX),
            ("RETURN -9223372036854775807 - 1 AS x", i64::MIN),
        ] {
            assert_eq!(int(&s, gql).await, x);
        }
        // GA01 (rmp #565): a float operation gives what IEEE 754 says.
        for (gql, params, want) in [
            ("RETURN $p * 2 AS x", huge.as_slice(), f64::INFINITY),
            ("RETURN $p * -2 AS x", huge.as_slice(), f64::NEG_INFINITY),
            ("RETURN $p + 1 AS x", nan.as_slice(), f64::NAN),
            ("RETURN 1e0 / 0e0 AS x", &[], f64::INFINITY),
            ("RETURN 0e0 / 0e0 AS x", &[], f64::NAN),
        ] {
            let params = params.iter().map(|(k, v)| (k.to_string(), v.clone()));
            let got = rows_with(&s, gql, params.collect()).await.unwrap();
            let [row] = &got[..] else { panic!("{gql}: {got:?}") };
            let same = matches!(row[..], [Value::Float(f)] if f == want || f.is_nan() && want.is_nan());
            assert!(same, "{gql}: {got:?}");
        }
        // An integer literal beyond INT64 is an integer (rmp #560).
        assert_eq!(
            rows(&s, "RETURN 9223372036854775808 AS x").await,
            [[Value::from(1u128 << 63)]]
        );
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// `LIMIT`, `OFFSET` and a path count take a non-negative `INT64`,
    /// also when no row reaches them.
    async fn a_wrong_limit_offset_or_count_is_refused(ctx) {
        let (db, s, dir) = open(ctx).await;
        let bad = [
            Value::Int(-1),
            Value::Float(1.0),
            string("1"),
            Value::Bool(true),
            Value::Null,
            list(vec![Value::Int(1)]),
        ]
        .map(|v| [("p", v)]);
        let mut cases: Vec<Case<'_>> = Vec::new();
        for p in &bad {
            for gql in [
                "MATCH (n:T) RETURN n.v AS x ORDER BY x LIMIT $p",
                "MATCH (n:T) RETURN n.v AS x ORDER BY x OFFSET $p",
                "MATCH (n:No) RETURN n.v AS x LIMIT $p",
                "MATCH (n:T) DETACH DELETE n RETURN 1 AS x LIMIT $p",
                "INSERT (:T) RETURN 1 AS x OFFSET $p",
            ] {
                // A negative number has a condition of its own.
                let code = if matches!(p[0].1, Value::Int(_)) { "22G02" } else { "22G03" };
                cases.push((gql, p, code));
            }
        }
        let shortest = "MATCH p = SHORTEST $p (a:T)-[:R]->*(b:U) RETURN PATH_LENGTH(p) AS x";
        let zero = [("p", Value::Int(0))];
        cases.extend([
            (shortest, zero.as_slice(), "22G0F"),
            (shortest, &bad[0], "22G0F"),
            (shortest, &bad[2], "22G03"),
            ("RETURN 1 AS x LIMIT 9223372036854775808", &[], "22003"),
            ("RETURN 1 AS x LIMIT -1", &[], "42001"),
            ("RETURN 1 AS x LIMIT '1'", &[], "42001"),
            ("RETURN 1 AS x LIMIT $missing", &[], "42002"),
            ("MATCH (a:T)-[:R]->{2,1}(b:U) RETURN 1 AS x", &[], "42000"),
        ]);
        refused(&s, &dir, "INSERT (:T {v: 1})-[:R]->(:U), (:T {v: 2})", &cases).await;
        assert!(rows(&s, "MATCH (n) RETURN n LIMIT 0").await.is_empty());
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Values no property holds, contradictory writes, and writes to
    /// something that is not an element or no longer exists. A statement
    /// that fails after a part of its writes leaves none of them.
    async fn a_wrong_write_is_refused_and_leaves_nothing(ctx) {
        let (db, s, dir) = open(ctx).await;
        let mixed = [("p", list(vec![Value::Int(1), string("a")]))];
        let holed = [("p", list(vec![Value::Int(1), Value::Null]))];
        let nested = [("p", list(vec![list(vec![Value::Int(1)])]))];
        let record = [("p", structures()[1].clone())];
        let mut cases: Vec<Case<'_>> = Vec::new();
        for p in [&mixed, &holed, &nested, &record] {
            for gql in [
                "INSERT (:T {v: $p})",
                "INSERT (:T)-[:R {v: $p}]->(:T)",
                "MATCH (n:T) SET n.v = $p",
                "MATCH (n:T) SET n = {w: 1, v: $p}",
                "MATCH ()-[r:R]->() SET r.v = $p",
                "INSERT (:T {v: 1}) INSERT (:T {v: $p})",
            ] {
                cases.push((gql, p, "22G03"));
            }
        }
        cases.extend([
            ("MATCH (n:T) SET n.v = n", [].as_slice(), "22G03"),
            ("MATCH p = (n:T) SET n.v = p", &[], "22G03"),
            // Contradictory assignments.
            ("INSERT (:T {a: 1, a: 2})", &[], "22G0M"),
            ("INSERT (:T)-[:R {a: 1, a: 2}]->(:T)", &[], "22G0M"),
            ("MATCH (n:T) SET n.a = 1, n.a = 2", &[], "22G0M"),
            ("MATCH (n:T), (m:T) SET n.a = 1, m.a = 2", &[], "22G0M"),
            // Not an element.
            ("MATCH (n) DELETE n.v", &[], "22G03"),
            ("MATCH (n) DELETE [n]", &[], "22G03"),
            ("LET a = 1 DELETE a", &[], "22G03"),
            ("LET a = 1 SET a.v = 1", &[], "42000"),
            ("LET a = 1 INSERT (a)-[:R]->(:T)", &[], "42000"),
            ("OPTIONAL MATCH (n:No) INSERT (n)-[:R]->(:T)", &[], "22004"),
            // An element deleted by the statement, or still connected.
            ("MATCH (n:T) DETACH DELETE n RETURN n.v AS x", &[], "22G11"),
            ("MATCH (n:T) DETACH DELETE n SET n.v = 2", &[], "22G11"),
            ("MATCH (n:T) DETACH DELETE n SET n:L", &[], "22G11"),
            ("MATCH ()-[r]->() DELETE r SET r.v = 3", &[], "22G11"),
            ("MATCH (n:T) DETACH DELETE n INSERT (n)-[:R]->(:U)", &[], "G1002"),
            ("MATCH (n:T) DELETE n", &[], "G1001"),
            // Names that do not exist.
            ("MATCH (n) SET m.v = 1", &[], "42002"),
            ("INSERT (a:T {v: b.v}), (b:T {v: 1})", &[], "42002"),
            ("INSERT (:T {v: $missing})", &[], "42002"),
            ("OPTIONAL MATCH (n:No) SET n.v = $missing", &[], "42002"),
            // The error comes after a part of the writes.
            ("FOR i IN [1, 0] INSERT (:T {v: 1 / i})", &[], "22012"),
            ("FOR i IN [1, 'a'] INSERT (:T {v: 1 + i})", &[], "22G03"),
            ("MATCH (n:T) SET n.v = 10 / (n.v - 2)", &[], "22012"),
            ("INSERT (:T {v: 1}) RETURN 1 / 0 AS x", &[], "22012"),
            ("INSERT (:T {v: 1}) NEXT RETURN 1 / 0 AS x", &[], "22012"),
        ]);
        let setup = "INSERT (:T {v: 1, w: 7})-[:R {v: 3}]->(:T {v: 2, w: 8})";
        refused(&s, &dir, setup, &cases).await;
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Each way a statement can break a constraint: a new node, a changed
    /// property, a replaced property set, and an added label.
    async fn a_write_that_breaks_a_constraint_is_refused(ctx) {
        let (db, s, dir) = open(ctx).await;
        let integer = ConstraintKind::PropertyType(vec![TypeSpec::Of(PropertyType::Integer)]);
        for (kind, label) in [
            (ConstraintKind::Unique, "U"),
            (ConstraintKind::Exists, "E"),
            (integer, "I"),
        ] {
            s.create_constraint("/public/lpg", kind, Entity::Node, label, &["v"])
                .await
                .unwrap();
        }
        let cases: &[Case<'_>] = &[
            ("INSERT (:U {v: 1})", &[], "22N79"),
            ("INSERT (:U {v: 1e0})", &[], "22N79"),
            ("INSERT (:U {v: 5}), (:U {v: 5})", &[], "22N79"),
            ("FOR i IN [7, 8, 7] INSERT (:U {v: i})", &[], "22N79"),
            ("MATCH (n:U) SET n.v = 1", &[], "22N79"),
            ("MATCH (n:U) SET n = {v: 1}", &[], "22N79"),
            ("MATCH (n:O) SET n:U", &[], "22N79"),
            ("INSERT (:E)", &[], "22N77"),
            ("INSERT (:E {v: NULL})", &[], "22N77"),
            ("MATCH (n:E) REMOVE n.v", &[], "22N77"),
            ("MATCH (n:E) SET n.v = NULL", &[], "22N77"),
            ("MATCH (n:E) SET n = {}", &[], "22N77"),
            ("MATCH (n:N) SET n:E", &[], "22N77"),
            ("INSERT (:I {v: 'a'})", &[], "22N78"),
            ("INSERT (:I {v: 1e0})", &[], "22N78"),
            ("MATCH (n:I) SET n.v = [1]", &[], "22N78"),
        ];
        let setup = "INSERT (:U {v: 1}), (:U {v: 2}), (:O {v: 1}), (:N), (:E {v: 1}), (:I {v: 1})";
        refused(&s, &dir, setup, cases).await;
        // A NULL is no value: it breaks neither uniqueness nor the type.
        rows(&s, "INSERT (:U), (:U), (:I)").await;
        drop(s);
        db.close().await.unwrap();
    }
}

//! Tests of lists and `COLLECT_LIST` (rmp #202: GV50, GF10, GF12, GF13),
//! `NEXT` (rmp #203, GQ20), `LET` and `FILTER` (rmp #204, GQ09, GQ08) and
//! temporal construction from epoch values with component access
//! (rmp #205).

use rand::RngExt;

use super::tests::support::{error, rows, session};
use super::{Params, collect, profile};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::index::{Entity, SchemaKind};
use crate::query::plan::Description;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

fn int(i: i64) -> Value {
    Value::Int(i)
}

fn list(vs: Vec<Value>) -> Value {
    Value::List(vs.into())
}

fn ints(vs: &[i64]) -> Value {
    list(vs.iter().map(|i| int(*i)).collect())
}

/// rmp #202 AC 1: the list constructor in its three spellings,
/// `CARDINALITY`, `SIZE`, `TRIM`, `||`, `COLLECT_LIST` (NULL dropped,
/// input order, `DISTINCT` keeps the first, `[]` for no input), a
/// membership test written in standard GQL, and `FOR` over a list.
#[test]
fn lists_and_collect_list() {
    let (_d, e) = db();
    assert_eq!(
        rows(
            &e,
            "RETURN [1, 2, 3] AS a, LIST [1, NULL] AS b, ARRAY [] AS c"
        ),
        vec![vec![
            ints(&[1, 2, 3]),
            list(vec![int(1), Value::Null]),
            list(Vec::new())
        ]]
    );
    assert_eq!(
        rows(
            &e,
            "RETURN CARDINALITY([1, 2]) AS a, SIZE([[1], [2, 3], []]) AS b, CARDINALITY([]) AS c"
        ),
        vec![vec![int(2), int(3), int(0)]]
    );
    assert_eq!(
        rows(
            &e,
            "RETURN TRIM([1, 2, 3], 1) AS a, TRIM([1, 2], 0) AS b, [1] || [2, 3] AS c, [1] || [] AS d"
        ),
        vec![vec![
            ints(&[1, 2]),
            ints(&[1, 2]),
            ints(&[1, 2, 3]),
            ints(&[1])
        ]]
    );
    assert_eq!(error(&e, "RETURN TRIM([1, 2], 3) AS a").code(), "22G0C");
    assert_eq!(error(&e, "RETURN TRIM([1, 2], -1) AS a").code(), "22G0C");
    assert_eq!(
        rows(
            &e,
            "FOR x IN [3, 1, 3, NULL, 2, 1] RETURN COLLECT_LIST(x) AS a, COLLECT_LIST(DISTINCT x) AS b"
        ),
        vec![vec![ints(&[3, 1, 3, 2, 1]), ints(&[3, 1, 2])]]
    );
    assert_eq!(
        rows(&e, "MATCH (n:Nope) RETURN COLLECT_LIST(n.k) AS l"),
        vec![vec![list(Vec::new())]]
    );
    rows(&e, "INSERT (:L {k: 2}), (:L {k: 1}), (:L {k: 2}), (:L)");
    let r = rows(&e, "MATCH (n:L) RETURN COLLECT_LIST(DISTINCT n.k) AS l");
    let Value::List(l) = &r[0][0] else {
        panic!("{r:?}")
    };
    let mut l = l.to_vec();
    l.sort_by(crate::types::total_cmp);
    assert_eq!(l, vec![int(1), int(2)]);
    assert_eq!(
        rows(
            &e,
            "MATCH (n:L) RETURN n.k AS k, COLLECT_LIST(n) AS ns ORDER BY k"
        )
        .iter()
        .map(|r| match &r[1] {
            Value::List(l) => l.len(),
            o => panic!("{o:?}"),
        })
        .collect::<Vec<_>>(),
        vec![1, 2, 1]
    );
    // Membership in standard GQL: a FOR … FILTER subquery.
    for (v, want) in [(2, true), (5, false)] {
        assert_eq!(
            rows(
                &e,
                &format!("RETURN EXISTS {{ FOR x IN [1, 2, 3] FILTER x = {v} RETURN x }} AS m")
            ),
            vec![vec![Value::Bool(want)]]
        );
    }
    assert_eq!(
        rows(&e, "FOR x IN [1, 2] RETURN x"),
        vec![vec![int(1)], vec![int(2)]]
    );
    // A flat list without NULL is a property value; others are not.
    rows(&e, "INSERT (:P {l: [1, 2]})");
    assert_eq!(
        rows(&e, "MATCH (p:P) RETURN p.l AS l, CARDINALITY(p.l) AS c"),
        vec![vec![ints(&[1, 2]), int(2)]]
    );
    assert_eq!(error(&e, "INSERT (:P {l: [1, NULL]})").code(), "22G03");
    // Lists are not booleans (42000 when bound, as for other literals).
    assert_eq!(error(&e, "RETURN [] AND false AS x").code(), "42000");
    assert_eq!(error(&e, "RETURN true OR [false] AS x").code(), "42000");
    assert_eq!(error(&e, "RETURN NOT [true] AS x").code(), "42000");
    // No `IN` predicate and no subscript (not in GQL.g4).
    assert_eq!(
        error(&e, "RETURN 2 IN [1, 2] AS x").code().chars().next(),
        Some('4')
    );
}

/// rmp #202 (FINDING on list comparison): `<`, `<=`, `>`, `>=` on lists
/// compare element by element and the first pair that is not equal
/// decides, a proper prefix being less (openCypher TCK `Comparison2`
/// [4]); `=` is element-wise in three-valued logic.
#[test]
fn list_comparison() {
    let (_d, e) = db();
    let cases: [(&str, Value); 9] = [
        ("[1, 0] >= [1]", Value::Bool(true)),
        ("[1, NULL] >= [1]", Value::Bool(true)),
        ("[1, 2] >= [1, NULL]", Value::Null),
        ("[1, 'a'] >= [1, NULL]", Value::Null),
        ("[1, 2] >= [3, NULL]", Value::Bool(false)),
        ("[1, 2] < [1, 2, 0]", Value::Bool(true)),
        ("[[1], [2]] < [[1], [3]]", Value::Bool(true)),
        ("[1, NULL] = [1, 2]", Value::Null),
        ("[1, 2] = [1]", Value::Bool(false)),
    ];
    for (x, want) in cases {
        assert_eq!(
            rows(&e, &format!("RETURN {x} AS r")),
            vec![vec![want.clone()]],
            "{x}"
        );
    }
}

/// The operators of `d` with their names, depth first.
fn find<'a>(d: &'a Description, name: &str, out: &mut Vec<&'a Description>) {
    if d.name == name {
        out.push(d);
    }
    d.children.iter().for_each(|c| find(c, name, out));
}

/// rmp #203 AC 1: the statement after `NEXT` sees only the result columns
/// of the one before, so it expands only the two first nodes; `YIELD`
/// narrows and renames the columns; a statement without a result hands
/// on one row once its writes are done; unknown and repeated yields fail.
#[test]
fn next_hands_on_the_result_table() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:L {k: 1})-[:R]->(:M {k: 10}), (a)-[:R]->(:M {k: 11}), \
         (b:L {k: 2})-[:R]->(:M {k: 20}), (c:L {k: 3})-[:R]->(:M {k: 30}), \
         (d:L {k: 4})-[:R]->(:M {k: 40})",
    );
    let text = "MATCH (n:L) RETURN n, n.k AS k ORDER BY k LIMIT 2 \
                NEXT MATCH (n)-[:R]->(m) RETURN m.k AS mk ORDER BY mk";
    assert_eq!(
        rows(&e, text),
        vec![vec![int(10)], vec![int(11)], vec![int(20)]]
    );
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
    collect(&mut c, &mut tx).unwrap();
    let d = c.profile().unwrap();
    let mut expands = Vec::new();
    find(&d, "Expand(All)", &mut expands);
    assert_eq!(expands.len(), 1, "{d:?}");
    let fed: u64 = expands[0]
        .children
        .iter()
        .map(|c| c.profile.as_ref().unwrap().rows)
        .sum();
    assert_eq!(fed, 2, "the expansion read the two first nodes only: {d:?}");
    tx.abort();

    assert_eq!(
        rows(
            &e,
            "MATCH (n:L) RETURN n.k AS k, n NEXT YIELD k AS key RETURN key ORDER BY key"
        ),
        vec![vec![int(1)], vec![int(2)], vec![int(3)], vec![int(4)]]
    );
    assert_eq!(
        error(&e, "MATCH (n:L) RETURN n.k AS k, n NEXT YIELD k RETURN n").code(),
        "42002"
    );
    assert_eq!(
        error(&e, "MATCH (n:L) RETURN n.k AS k NEXT YIELD z RETURN z").code(),
        "42002"
    );
    assert_eq!(
        error(&e, "MATCH (n:L) RETURN n.k AS k NEXT YIELD k, k RETURN k").code(),
        "42000"
    );
    // A variable of the first statement that it did not return is gone.
    assert_eq!(
        error(&e, "MATCH (n:L) RETURN n.k AS k NEXT RETURN n").code(),
        "42002"
    );
    // No result: one row after the writes.
    assert_eq!(
        rows(
            &e,
            "INSERT (:Z), (:Z) NEXT MATCH (z:Z) RETURN count(z) AS c"
        ),
        vec![vec![int(2)]]
    );
    // Three statements in a block.
    assert_eq!(
        rows(
            &e,
            "MATCH (n:L) RETURN n.k AS k NEXT FILTER k > 2 RETURN k NEXT RETURN sum(k) AS s"
        ),
        vec![vec![int(7)]]
    );
    // Two catalog-modifying statements joined by `NEXT`: 42000 without a
    // cause (opengql/tck `Create1.feature` [9]; DECISION 1707 on rmp #203).
    // So is one in a nested query or data-modifying procedure.
    for text in [
        "CREATE SCHEMA /foo NEXT CREATE SCHEMA /fee",
        "RETURN 1 AS x NEXT CREATE SCHEMA /foo NEXT CREATE SCHEMA /fee",
        "RETURN VALUE { CALL { CREATE SCHEMA /foo } RETURN 1 AS x } AS x",
        "MATCH (n:L) WHERE EXISTS { CALL { CREATE SCHEMA /foo } RETURN 1 AS x } RETURN n",
    ] {
        let err = error(&e, text);
        assert_eq!(err.code(), "42000", "{text}: {err}");
        assert!(err.cause().is_none(), "{text}: {err}");
    }
    let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
    let mut there = |name: &str| tx.lookup(crate::catalog::ROOT, name).unwrap().is_some();
    assert!(!there("foo") && !there("fee"));
}

/// A catalog-modifying statement before and after `NEXT` and in the body of
/// a `CALL` runs once per row and keeps the rows (GP18; rmp #543).
#[test]
fn catalog_statements_among_data_statements() {
    let (_d, e) = db();
    let there = |name: &str| {
        let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
        tx.lookup(crate::catalog::ROOT, name).unwrap().is_some()
    };
    rows(&e, "INSERT (:L {k: 1}), (:L {k: 2}), (:L {k: 3})");
    let q = "CREATE SCHEMA /a NEXT MATCH (n:L) RETURN COUNT(*) AS c";
    assert_eq!(rows(&e, q), vec![vec![int(3)]]);
    assert!(there("a"));
    let q = "MATCH (n:L) CALL { CREATE SCHEMA IF NOT EXISTS /b NEXT RETURN 1 AS one } \
             RETURN SUM(n.k) AS k, SUM(one) AS c";
    assert_eq!(rows(&e, q), vec![vec![int(6), int(3)]]);
    assert!(there("b"));
    // Once per row: the second run finds the schema.
    let q = "MATCH (n:L) CALL { CREATE SCHEMA /c } RETURN n.k AS k";
    let err = error(&e, q);
    assert_eq!(err.code(), "42000", "{err}");
    assert!(!there("c"));
    // No row, no run.
    let q = "MATCH (n:None) CALL { CREATE SCHEMA /c } RETURN n";
    assert!(rows(&e, q).is_empty());
    assert!(!there("c"));
    // A call among catalog-modifying statements.
    rows(
        &e,
        "CREATE SCHEMA /d CALL { DROP SCHEMA /a } DROP SCHEMA /b",
    );
    assert!(there("d") && !there("a") && !there("b"));
}

/// `DROP … IF EXISTS` of an object whose parent does not exist drops
/// nothing (opengql/tck `drop1.feature` [7]; rmp #522).
#[test]
fn drop_if_exists_without_the_parent() {
    let (_d, e) = db();
    for text in [
        "DROP SCHEMA IF EXISTS /no/s",
        "DROP GRAPH IF EXISTS /no/g",
        "DROP GRAPH TYPE IF EXISTS /no/t",
    ] {
        rows(&e, text);
        let err = error(&e, &text.replace("IF EXISTS ", ""));
        assert_eq!(err.code(), "42000", "{text}: {err}");
    }
}

/// A predicate is no delete item, before any row (openCypher TCK
/// `Delete1.feature` [8]; rmp #522).
#[test]
fn deleting_a_predicate_is_refused() {
    let (_d, e) = db();
    for item in ["n:L", "n IS NULL", "n.k = 1", "NOT n.b", "EXISTS { (n) }"] {
        let err = error(&e, &format!("MATCH (n:None) DELETE {item}"));
        assert_eq!(err.code(), "22G03", "{item}: {err}");
    }
}

/// rmp #204 AC 1: `LET` defines each variable in order, later statements
/// and `FILTER` see it, a node keeps its kind; redefinitions, aggregates
/// and a value type fail.
#[test]
fn let_and_filter() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:L {k: 1})-[:R]->(:M {k: 10}), (:L {k: 2}), (:L {k: 3})",
    );
    assert_eq!(
        rows(&e, "MATCH (n:L) LET d = n.k * 2 RETURN d ORDER BY d"),
        vec![vec![int(2)], vec![int(4)], vec![int(6)]]
    );
    for f in ["FILTER d > 2", "FILTER WHERE d > 2"] {
        assert_eq!(
            rows(
                &e,
                &format!("MATCH (n:L) LET d = n.k * 2 {f} RETURN d ORDER BY d")
            ),
            vec![vec![int(4)], vec![int(6)]],
            "{f}"
        );
    }
    assert_eq!(
        rows(&e, "LET a = 1, c = 3 LET b = a + 1 RETURN a, b"),
        vec![vec![int(1), int(2)]]
    );
    assert_eq!(rows(&e, "LET VALUE a = 5 RETURN a"), vec![vec![int(5)]]);
    assert_eq!(
        rows(
            &e,
            "MATCH (n:L {k: 1}) LET m = n MATCH (m)-[:R]->(x) RETURN x.k AS k"
        ),
        vec![vec![int(10)]]
    );
    assert_eq!(error(&e, "MATCH (n:L) LET n = 1 RETURN n").code(), "42000");
    assert_eq!(
        error(&e, "MATCH (n:L) LET c = count(n) RETURN c").code(),
        "42000"
    );
    assert_eq!(
        rows(&e, "LET VALUE a :: INT64 = 1 RETURN a"),
        vec![vec![int(1)]]
    );
    assert_eq!(
        error(&e, "LET VALUE a :: INT64 = 'x' RETURN a").code(),
        "22G03"
    );
    // A non-boolean condition fails when evaluated, as in WHERE.
    assert_eq!(error(&e, "MATCH (n:L) FILTER n.k RETURN n").code(), "22G03");
    assert_eq!(error(&e, "MATCH (n:L) FILTER 1 RETURN n").code(), "42000");
}

/// The civil date of `days` since 1970-01-01 (H. Hinnant,
/// "chrono-Compatible Low-Level Date Algorithms", `civil_from_days`): the
/// oracle, independent of jiff.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

lpg_test! {
    /// rmp #205 AC 1: `ZONED_DATETIME({epochMillis: 0})`'s year is 1970;
    /// for seeded epoch values from 1600 to 2400 (before 1970 and after
    /// 2038), the year, month, day, hour, minute, second, day of week and
    /// nanosecond of `ZONED_DATETIME`, `LOCAL_DATETIME` and `DATE` built
    /// from `epochMillis` or `epochSeconds` match the civil calendar of an
    /// independent oracle; the epoch components read back the input.
    fn epoch_construction_matches_the_civil_calendar(ctx) {
        let (_d, e) = db();
        assert_eq!(
            rows(&e, "RETURN (ZONED_DATETIME({epochMillis: 0})).`year` AS y"),
            vec![vec![int(1970)]]
        );
        let mut rng = ctx.stream("epochs");
        let (lo, hi) = (-11_676_096_000i64, 13_569_465_600i64);
        let mut texts = Vec::new();
        let mut want = Vec::new();
        for i in 0..200 {
            let s = match i {
                0 => -1,
                1 => 2_147_483_648,
                _ => rng.random_range(lo..hi),
            };
            let ns = rng.random_range(0..1_000_000_000i64);
            let days = s.div_euclid(86_400);
            let sod = s.rem_euclid(86_400);
            let (y, m, d) = civil(days);
            let dow = (days + 3).rem_euclid(7) + 1;
            texts.push(format!(
                "RETURN (ZONED_DATETIME({{epochSeconds: {s}, nanosecond: {ns}}})) AS z, \
                 (LOCAL_DATETIME({{epochMillis: {ms}}})) AS l, (DATE({{epochMillis: {ms}}})) AS d \
                 NEXT RETURN z.`year` AS y, z.`month` AS m, z.`day` AS d0, z.`hour` AS h, \
                 z.`minute` AS mi, z.`second` AS sec, z.`dayOfWeek` AS w, z.`nanosecond` AS n, \
                 z.`epochSeconds` AS es, l.`year` AS ly, l.`month` AS lm, l.`day` AS ld, \
                 d.`year` AS dy, d.`month` AS dm, d.`day` AS dd, z.`epochMillis` AS zms",
                ms = s * 1000
            ));
            want.push(vec![
                int(y),
                int(m),
                int(d),
                int(sod / 3600),
                int(sod % 3600 / 60),
                int(sod % 60),
                int(dow),
                int(ns),
                int(s),
                int(y),
                int(m),
                int(d),
                int(y),
                int(m),
                int(d),
                int(s * 1000 + ns / 1_000_000),
            ]);
        }
        for (t, w) in texts.iter().zip(&want) {
            assert_eq!(rows(&e, t), vec![w.clone()], "{t}");
        }
    }
}

/// rmp #205 (DECISION 1637): mixed epoch and civil fields fail with
/// 22G05, a non-integer epoch with 22G06, an epoch outside the range with
/// 22008, an unknown component with 22G05; a component a `DATE` lacks
/// fails with 22G05.
#[test]
fn epoch_construction_errors() {
    let (_d, e) = db();
    assert_eq!(
        error(
            &e,
            "RETURN ZONED_DATETIME({epochMillis: 0, `year`: 1970}) AS z"
        )
        .code(),
        "22G05"
    );
    assert_eq!(
        error(&e, "RETURN ZONED_DATETIME({epochMillis: '0'}) AS z").code(),
        "22G06"
    );
    assert_eq!(
        error(
            &e,
            "RETURN ZONED_DATETIME({epochSeconds: 9223372036854775807}) AS z"
        )
        .code(),
        "22008"
    );
    assert_eq!(
        error(&e, "RETURN (DATE({epochMillis: 0})).`century` AS c").code(),
        "22G05"
    );
    assert_eq!(
        error(&e, "RETURN (DATE({epochMillis: 0})).`hour` AS h").code(),
        "22G05"
    );
}

/// rmp #417, #497: the items of a row's `SET` or `REMOVE` are written
/// together, and every value is the one from before the `SET`, also through
/// another variable of the same element. Items may alternate between more
/// elements than are held at once.
#[test]
fn items_of_a_row_are_written_together() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:S {id: 0, a: 1, b: 2})-[:T {w: 1}]->(:S {id: 1})",
    );
    // Every kind of item on one node, which two variables name.
    let r = rows(
        &e,
        "MATCH (n:S), (m:S) WHERE n.id = 0 AND m.id = 0 \
         SET n.a = 10, m.c = n.a + 1, n:X, n.b = NULL, m.d = 4, m:X \
         RETURN n.a AS a, n.b AS b, n.c AS c, m.d AS d",
    );
    assert_eq!(r, vec![vec![int(10), Value::Null, int(2), int(4)]]);
    assert_eq!(
        rows(&e, "MATCH (n:X&S) RETURN n.id AS id, n.c AS c"),
        vec![vec![int(0), int(2)]]
    );
    // One element by two names: still one assignment per property.
    for set in [
        "n.a = 1, m.a = 2",
        "n = {a: 1}, m.b = 2",
        "n.b = 2, m = {a: 1}",
    ] {
        let gql = format!("MATCH (n:S), (m:S) WHERE n.id = 0 AND m.id = 0 SET {set}");
        assert_eq!(error(&e, &gql).code(), "22G0M", "{set}");
    }
    // An edge, and the removal of properties and of a label.
    rows(&e, "MATCH ()-[t:T]->() SET t.w = 2, t.v = t.w + 1");
    assert_eq!(
        rows(&e, "MATCH ()-[t:T]->() RETURN t.w AS w, t.v AS v"),
        vec![vec![int(2), int(2)]]
    );
    rows(
        &e,
        "MATCH (n:X)-[t:T]->() REMOVE n.a, n:X, n.c, t.w, n.none, n:None",
    );
    assert_eq!(
        rows(
            &e,
            "MATCH (n:S)-[t:T]->() \
             RETURN n.a AS a, n.c AS c, n.d AS d, t.w AS w, t.v AS v"
        ),
        vec![vec![Value::Null, Value::Null, int(4), Value::Null, int(2)]]
    );
    assert!(rows(&e, "MATCH (n:X) RETURN n.id AS id").is_empty());
    // Twelve nodes, two rounds of items over them.
    let nodes: Vec<String> = (0..12).map(|i| format!("(n{i}:R {{id: {i}}})")).collect();
    let round = |p: &str| -> Vec<String> { (0..12).map(|i| format!("n{i}.{p} = {i}")).collect() };
    rows(
        &e,
        &format!(
            "INSERT {} SET {}, {}",
            nodes.join(", "),
            round("p").join(", "),
            round("q").join(", ")
        ),
    );
    assert_eq!(
        rows(
            &e,
            "MATCH (n:R) WHERE n.p = n.id AND n.q = n.id RETURN count(*) AS c"
        ),
        vec![vec![int(12)]]
    );
}

/// rmp #497: every item of a `SET` reads the values from before the `SET`,
/// as an SQL `UPDATE`, in each form of item and of value. Each case starts
/// from `(a:S {id: 0, w: 1, v: 5, s: 'a'})-[:T {w: 1}]->(b:S {id: 1, w: 7})` and
/// states what the query after the `SET` gives.
#[test]
fn the_items_of_a_set_read_the_values_from_before_it() {
    let yes = Value::Bool(true);
    let no = Value::Bool(false);
    let two = "MATCH (n:S), (m:S) WHERE n.id = 0 AND m.id = 0";
    let n = "MATCH (n:S {id: 0})";
    let cases: Vec<(String, &str, Vec<Value>)> = vec![
        // Items of one variable, on a node and on an edge.
        (
            format!("{n} SET n.w = 2, n.v = n.w + 1"),
            "MATCH (n:S {id: 0}) RETURN n.w AS w, n.v AS v",
            vec![int(2), int(2)],
        ),
        (
            "MATCH ()-[t:T]->() SET t.w = 2, t.v = t.w + 1".into(),
            "MATCH ()-[t:T]->() RETURN t.w AS w, t.v AS v",
            vec![int(2), int(2)],
        ),
        (
            format!("{n} SET n.w = n.v, n.v = n.w"),
            "MATCH (n:S {id: 0}) RETURN n.w AS w, n.v AS v",
            vec![int(5), int(1)],
        ),
        // Two variables on one element, and on two.
        (
            format!("{two} SET n.w = 2, m.v = m.w + 1, n.u = m.v"),
            "MATCH (n:S {id: 0}) RETURN n.w AS w, n.v AS v, n.u AS u",
            vec![int(2), int(2), int(5)],
        ),
        (
            "MATCH (a:S)-[:T]->(b:S) SET a.w = b.w, b.w = a.w".into(),
            "MATCH (a:S)-[:T]->(b:S) RETURN a.w AS a, b.w AS b",
            vec![int(7), int(1)],
        ),
        // All properties: an item that replaces them, and one that reads
        // them afterwards; the element that is replaced may be another one.
        (
            "MATCH (a:S)-[:T]->(b:S) SET a = {id: a.id, x: a.w}, b.x = a.w, b.y = a.v".into(),
            "MATCH (a:S)-[:T]->(b:S) RETURN a.w AS w, a.x AS ax, b.x AS bx, b.y AS y",
            vec![Value::Null, int(1), int(1), int(5)],
        ),
        (
            "MATCH (a:S)-[:T]->(b:S) SET a.w = 2, b = {id: 1, x: a.w, y: a.w + b.w}".into(),
            "MATCH (b:S {id: 1}) RETURN b.w AS w, b.x AS x, b.y AS y",
            vec![Value::Null, int(1), int(8)],
        ),
        // A label test after the item that adds the label.
        (
            format!(
                "{two} SET n:X, n.x = EXISTS {{ MATCH (n:X) }}, \
                 m.y = CASE WHEN EXISTS {{ MATCH (m:X) }} THEN 1 ELSE 0 END"
            ),
            "MATCH (n:X) RETURN n.x AS x, n.y AS y",
            vec![no.clone(), int(0)],
        ),
        // Subqueries.
        (
            format!(
                "{n} SET n.w = 7, \
                 n.x = VALUE {{ MATCH (m:S) WHERE m.w = 7 RETURN COUNT(*) AS q }}, \
                 n.y = EXISTS {{ MATCH (m:S) WHERE m.w = 1 }}"
            ),
            "MATCH (n:S {id: 0}) RETURN n.x AS x, n.y AS y",
            vec![int(1), yes],
        ),
        // A function, COALESCE, NULLIF and a list.
        (
            format!("{n} SET n.s = 'b', n.x = UPPER(n.s)"),
            "MATCH (n:S {id: 0}) RETURN n.s AS s, n.x AS x",
            vec![Value::string("b"), Value::string("A")],
        ),
        (
            format!("{n} SET n.w = NULL, n.x = COALESCE(n.w, -1), n.y = NULLIF(n.w, 5)"),
            "MATCH (n:S {id: 0}) RETURN n.w AS w, n.x AS x, n.y AS y",
            vec![Value::Null, int(1), int(1)],
        ),
        (
            format!("{n} SET n.w = 2, n.x = [n.w, n.v]"),
            "MATCH (n:S {id: 0}) RETURN n.x AS x",
            vec![ints(&[1, 5])],
        ),
    ];
    let mut wrong = Vec::new();
    for (set, query, want) in cases {
        let (_d, e) = db();
        rows(
            &e,
            "INSERT (:S {id: 0, w: 1, v: 5, s: 'a'})-[:T {w: 1}]->(:S {id: 1, w: 7})",
        );
        rows(&e, &set);
        let got = rows(&e, query);
        if got != vec![want.clone()] {
            wrong.push(format!("{set}\n  got  {got:?}\n  want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// rmp #497: no row of a `SET` reads what another row wrote, so the order
/// of the rows does not matter. Where two rows assign different values to
/// one property, the later row's value stays.
#[test]
fn the_rows_of_a_set_do_not_see_each_other() {
    let mut wrong = Vec::new();
    let mut check = |what: &str, got: Vec<Vec<Value>>, want: &[i64]| {
        let want: Vec<Vec<Value>> = (0..)
            .zip(want)
            .map(|(id, v)| vec![int(id), int(*v)])
            .collect();
        if got != want {
            wrong.push(format!("{what}: got {got:?}, want {want:?}"));
        }
    };
    let values = "MATCH (n:C) RETURN n.id AS id, n.v AS v ORDER BY id";
    // Each node of a chain takes its neighbour's value, in both orders.
    for order in ["ASC", "DESC"] {
        let (_d, e) = db();
        rows(
            &e,
            "INSERT (:C {id: 0, v: 10})-[:N]->(:C {id: 1, v: 11})\
             -[:N]->(:C {id: 2, v: 12})-[:N]->(:C {id: 3, v: 13})",
        );
        let chain = format!("MATCH (a:C)-[:N]->(b:C) LET i = a.id ORDER BY i {order}");
        rows(&e, &format!("{chain} SET b.v = a.v"));
        check(order, rows(&e, values), &[10, 10, 11, 12]);
        rows(&e, &format!("{chain} SET a.v = b.v"));
        check(order, rows(&e, values), &[10, 11, 12, 12]);
        // A subquery sees no row's write either.
        rows(
            &e,
            &format!("{chain} SET a.v = VALUE {{ MATCH (m:C) RETURN MAX(m.v) AS q }} + 1"),
        );
        check(order, rows(&e, values), &[13, 13, 13, 12]);
    }
    // Several rows for one node: each computes the same value.
    let (_d, e) = db();
    rows(&e, "INSERT (:C {id: 0, v: 1})");
    rows(&e, "MATCH (n:C) FOR i IN [1, 2, 3] SET n.v = n.v + 1");
    check("one value", rows(&e, values), &[2]);
    // Different values: the last row's stays.
    rows(&e, "MATCH (n:C) FOR i IN [10, 30, 20] SET n.v = n.v + i");
    check("different values", rows(&e, values), &[22]);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// rmp #497: a constraint is checked on the record that all the items of a
/// row leave, not on one that an item before a read leaves.
#[test]
fn a_constraint_is_checked_after_the_last_item_of_a_set() {
    let (_d, e) = db();
    rows(&e, "INSERT (:U {k: 1}), (:A {k: 1})");
    let u = e.token(TokenKind::Label, "U").unwrap();
    let k = e.token(TokenKind::PropertyKey, "k").unwrap();
    e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, u, &[k])
        .unwrap();
    // `:U` alone would repeat the key 1.
    rows(&e, "MATCH (n:A) SET n:U, n.k = n.k + 1");
    assert_eq!(
        rows(&e, "MATCH (n:U) RETURN n.k AS k ORDER BY k"),
        vec![vec![int(1)], vec![int(2)]]
    );
    let err = error(&e, "MATCH (n:A) SET n.x = 3, n.k = n.k - 1");
    assert_eq!(err.code(), "22N79");
    assert_eq!(
        rows(&e, "MATCH (n:A) RETURN n.k AS k, n.x AS x"),
        vec![vec![int(2), Value::Null]]
    );
}

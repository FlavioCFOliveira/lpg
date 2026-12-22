//! Tests of lists and `COLLECT_LIST` (rmp #202: GV50, GF10, GF12, GF13),
//! `NEXT` (rmp #203, GQ20), `LET` and `FILTER` (rmp #204, GQ09, GQ08) and
//! temporal construction from epoch values with component access
//! (rmp #205).

use rand::RngExt;

use super::tests::support::{error, rows, session};
use super::{Params, collect, profile};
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
    // A catalog-modifying statement in a block: 42000 without a cause
    // (opengql/tck `Create1.feature` [9]; DECISION 1707 on rmp #203),
    // before or after `NEXT`, and nothing is created.
    for text in [
        "CREATE SCHEMA /foo NEXT CREATE SCHEMA /fee",
        "CREATE PROPERTY GRAPH g2 ANY NEXT MATCH (n) RETURN n",
        "MATCH (n:L) RETURN n NEXT CREATE SCHEMA /fee",
    ] {
        let err = error(&e, text);
        assert_eq!(err.code(), "42000", "{text}: {err}");
        assert!(err.cause().is_none(), "{text}: {err}");
    }
    let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
    for name in ["foo", "fee", "g2"] {
        assert!(
            tx.lookup(crate::catalog::ROOT, name).unwrap().is_none(),
            "{name}"
        );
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
        rows(&e, "LET a = 1, b = a + 1 RETURN a, b"),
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
        error(&e, "LET VALUE a :: INT64 = 1 RETURN a").code(),
        "42001"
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

/// rmp #417: the items of a row's `SET` or `REMOVE` are written together,
/// and give what writing them one after the other gives: an item reads
/// what the items before it wrote, also through another variable of the
/// same element, and items may alternate between more elements than are
/// held at once.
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
    assert_eq!(r, vec![vec![int(10), Value::Null, int(11), int(4)]]);
    assert_eq!(
        rows(&e, "MATCH (n:X&S) RETURN n.id AS id, n.c AS c"),
        vec![vec![int(0), int(11)]]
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
        vec![vec![int(2), int(3)]]
    );
    rows(
        &e,
        "MATCH (n:X)-[t:T]->() REMOVE n.a, n:X, n.c, t.w, n.none, n:None",
    );
    assert_eq!(
        rows(
            &e,
            "MATCH (n:S)-[t:T]->() \
             RETURN n.a AS a, n.c AS c, n.d AS d, t.w AS w, t.v AS v, n IS X AS x"
        ),
        vec![vec![
            Value::Null,
            Value::Null,
            int(4),
            Value::Null,
            int(3),
            Value::Bool(false)
        ]]
    );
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

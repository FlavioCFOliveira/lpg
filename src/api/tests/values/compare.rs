//! Comparison of any two values (GA04) and of paths (GA09): rmp #589.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

/// Two values of each type group, the lesser one first in the total order,
/// and whether `<` orders the group.
const GROUPS: [(&str, &str, bool); 19] = [
    ("LET a = {a: 1}, b = {a: 2}", "record", true),
    ("MATCH (a:N {i: 0}), (b:N {i: 1})", "node", false),
    (
        "MATCH ()-[a:E {i: 0}]->(), ()-[b:E {i: 1}]->()",
        "edge",
        false,
    ),
    ("LET a = [1], b = [1, 2]", "list", true),
    (
        "MATCH a = (:N {i: 0}) MATCH b = (:N {i: 0})-[:E]->()",
        "path",
        true,
    ),
    ("LET a = $p, b = $q", "point", false),
    (
        "LET a = DATETIME '2024-01-01T00:00:00Z', b = DATETIME '2024-01-01T00:00:01Z'",
        "zoned datetime",
        true,
    ),
    (
        "LET a = DATETIME '2024-01-01T00:00:00', b = DATETIME '2024-01-01T00:00:01'",
        "local datetime",
        true,
    ),
    (
        "LET a = DATE '2024-01-01', b = DATE '2024-01-02'",
        "date",
        true,
    ),
    (
        "LET a = TIME '10:00:00Z', b = TIME '10:00:01Z'",
        "zoned time",
        true,
    ),
    (
        "LET a = TIME '10:00:00', b = TIME '10:00:01'",
        "local time",
        true,
    ),
    (
        "LET a = DURATION 'P1D', b = DURATION 'P2D'",
        "duration",
        false,
    ),
    ("LET a = 'a', b = 'b'", "string", true),
    ("LET a = X'00', b = X'01'", "bytes", true),
    ("LET a = FALSE, b = TRUE", "boolean", true),
    ("LET a = 1, b = 1.5M", "number", true),
    (
        "LET a = (GRAPH CURRENT_GRAPH), b = (GRAPH g2)",
        "graph",
        false,
    ),
    (
        "LET a = TABLE { RETURN 1 AS x }, b = TABLE { FOR x IN [1, 1] RETURN x }",
        "table",
        false,
    ),
    ("LET a = NULL, b = NULL", "null", false),
];

lpg_test! {
    /// `=`, `<>`, `<`, `<=`, `>` and `>=` for each pair of type groups, inside
    /// a list too, with the order of `ORDER BY` and the groups of `DISTINCT`.
    async fn every_pair_of_types(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (a:N {i: 0})-[:E {i: 0}]->(b:N {i: 1})-[:E {i: 1}]->(a)").await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        let point = |x| crate::test_support::r#gen::values::point(crate::types::Srid::Cartesian2D, &[x, 0.0]);
        let mut given = param("p", point(1.0));
        given.insert("q".into(), point(2.0));
        let mut values = Vec::new();
        for (text, name, _) in GROUPS {
            let r = rows_with(&s, &format!("{text} RETURN a, b"), given.clone()).await;
            let r = r.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(r.len(), 1, "{name}");
            values.extend(r[0].iter().cloned());
        }
        let ops = "$a = $b, $a <> $b, $a < $b, $a <= $b, $a > $b, $a >= $b";
        let direct = format!("RETURN {ops}");
        let listed = format!("RETURN {}", ops.replace("$a", "[$a]").replace("$b", "[$b]"));
        for (i, a) in values.iter().enumerate() {
            for (j, b) in values.iter().enumerate() {
                let (ga, gb) = (GROUPS[i / 2], GROUPS[j / 2]);
                let null = ga.1 == "null" || gb.1 == "null";
                let want = if null {
                    [None; 6]
                } else {
                    let eq = i == j;
                    let (lt, gt) = if i / 2 != j / 2 {
                        (None, None)
                    } else if ga.2 {
                        (Some(i < j), Some(i > j))
                    } else {
                        (None, None)
                    };
                    // Two equal durations or points are `<=`.
                    let or_eq = |t: Option<bool>| match t {
                        Some(t) => Some(t || eq),
                        None if eq && ["duration", "point"].contains(&ga.1) => Some(true),
                        None => None,
                    };
                    [Some(eq), Some(!eq), lt, or_eq(lt), gt, or_eq(gt)]
                };
                let want: Vec<Value> = want.iter().map(|t| t.map_or(Value::Null, Value::Bool)).collect();
                let mut p = param("a", a.clone());
                p.insert("b".into(), b.clone());
                let got = rows_with(&s, &direct, p.clone()).await.unwrap();
                assert_eq!(got, std::slice::from_ref(&want), "{} and {}: {a:?}, {b:?}", ga.1, gb.1);
                // A list compares as its element, but two equal lists of
                // elements without an order are UNKNOWN for `<` and `>`.
                let got = rows_with(&s, &listed, p).await.unwrap();
                assert_eq!(got[0][..2], want[..2], "[{}] and [{}]", ga.1, gb.1);
            }
        }
        // The two of a group follow each other, and the groups the total
        // order; NULL is last.
        for step in [1, 7, 11, 25] {
            let n = values.len();
            let mixed: Vec<Value> = (0..n).map(|i| values[i * step % n].clone()).collect();
            let all = Value::List(mixed.iter().chain(&mixed).cloned().collect());
            let q = "FOR v IN $l RETURN DISTINCT v ORDER BY v";
            let got = rows_with(&s, q, param("l", all.clone())).await.unwrap();
            let got: Vec<Value> = got.into_iter().map(|mut r| r.remove(0)).collect();
            // `a` before `b` where the order says so.
            assert_eq!(got.len(), 2 * GROUPS.len() - 1);
            for (i, v) in got.iter().enumerate() {
                let g = i / 2;
                if ["graph", "table", "node", "edge"].contains(&GROUPS[g].1) {
                    assert!(values[2 * g..2 * g + 2].contains(v), "{i}: {v:?}");
                } else {
                    assert_eq!(v, &values[i], "{}", GROUPS[g].1);
                }
            }
            let q = "FOR v IN $l RETURN v, COUNT(*) AS k GROUP BY v NEXT RETURN k, COUNT(*) AS c ORDER BY k";
            let got = rows_with(&s, q, param("l", all)).await.unwrap();
            assert_eq!(shown(&got), "2, 36; 4, 1");
        }
    }
}

lpg_test! {
    /// GA09: `<` on paths is a total order, that of `ORDER BY`; a proper
    /// prefix is less, and equal paths have one group.
    async fn paths_have_a_total_order(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (a:S {i: 0})-[:L]->(b:S {i: 1})-[:L]->(c:S {i: 2})-[:L]->(a), (a)-[:L]->(c), (b)-[:M]->(b)").await;
        let paths = rows(&s, "MATCH p = (:S)-[]->{0,3}(:S) RETURN p ORDER BY p").await;
        assert!(paths.len() > 20);
        let q = "RETURN $p < $q, $p <= $q, $p > $q, $p >= $q, $p = $q, [$p] < [$q]";
        for (i, a) in paths.iter().enumerate() {
            for (j, b) in paths.iter().enumerate() {
                let mut p = param("p", a[0].clone());
                p.insert("q".into(), b[0].clone());
                let want = [i < j, i <= j, i > j, i >= j, i == j, i < j].map(Value::Bool);
                assert_eq!(rows_with(&s, q, p).await.unwrap(), [want.to_vec()], "{a:?} {b:?}");
            }
        }
        check(&s, &[
            ("MATCH p = (a:S {i: 0})-[]->(b:S {i: 1}) MATCH q = (a)-[]->(b)-[]->(c:S {i: 2}) RETURN p < q, p < p, p <= p, p = p", "TRUE, FALSE, TRUE, TRUE"),
            ("MATCH p = (:S {i: 0})-[:L]->(:S {i: 1}) MATCH q = (:S {i: 0})-[:L]->(:S {i: 1}) RETURN p = q", "TRUE"),
            ("MATCH p = (:S)-[]->{0,2}(:S) RETURN COUNT(*) AS n, COUNT(DISTINCT p) AS d NEXT RETURN n = d", "TRUE"),
        ]).await;
    }
}

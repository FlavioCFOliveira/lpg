//! Graph and table values, and the parameters that name objects: rmp #581
//! and #582.

use super::*;
use crate::auth::{Action, Object};
use crate::obs::names::store_size::SPILL_BYTES;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::types::Table;

/// `/public/g2` with two nodes, `/public/g3` with three, and one node in the
/// default graph.
async fn graphs(s: &Session) {
    for q in [
        "INSERT (:P {x: 1})",
        "CREATE GRAPH g2 ANY",
        "CREATE GRAPH g3 ANY",
        "USE g2 INSERT (:P {x: 10}), (:P {x: 20})",
        "USE g3 INSERT (:P {x: 100}), (:P {x: 200}), (:P {x: 300})",
    ] {
        rows(s, q).await;
    }
}

fn table(rows: &[(i64, &str)]) -> Value {
    let rows = rows.iter().map(|(a, b)| vec![Value::Int(*a), string(b)]);
    Value::Table(Table::new(["a", "b"], rows).unwrap())
}

lpg_test! {
    /// rmp #582: graph and table parameters, and the same text with another
    /// graph, whose first plan is cached.
    async fn graph_and_table_parameters(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        graphs(&s).await;
        let q = "USE $g MATCH (n:P) RETURN SUM(n.x) AS s";
        for _ in 0..2 {
            for (path, sum) in [("/public/g2", 30), ("/public/g3", 600), ("/public/lpg", 1)] {
                let g = s.graph(path).await.unwrap();
                assert_eq!(rows_with(&s, q, param("g", g.clone())).await.unwrap(), [[Value::Int(sum)]]);
                assert_eq!(s.graph_path(&g).await.unwrap(), path);
                let r = rows_with(&s, &q.replace("$g", "$$g"), param("g", string(path))).await;
                assert_eq!(r.unwrap(), [[Value::Int(sum)]]);
                let r = rows_with(&s, &q.replace("$g", "$$g"), param("g", g)).await;
                assert_eq!(r.unwrap(), [[Value::Int(sum)]]);
            }
        }
        let mut p = param("g", s.graph("/public/g2").await.unwrap());
        p.insert("h".into(), s.graph("/public/g2").await.unwrap());
        p.insert("k".into(), s.graph("/public/g3").await.unwrap());
        p.insert("t".into(), table(&[(1, "x"), (2, "y"), (2, "y")]));
        p.insert("u".into(), table(&[(2, "y"), (1, "x"), (2, "y")]));
        p.insert("n".into(), Value::Int(1));
        check_with(&s, &p, &[
            ("RETURN $g = $h, $g = $k, $g <> $k, $g = (GRAPH g2), $g = NULL, $g = 1, $g < $k", "TRUE, FALSE, TRUE, TRUE, NULL, FALSE, NULL"),
            ("RETURN $g IS TYPED ANY GRAPH, $t IS TYPED ANY GRAPH, $g IS TYPED ANY, $g IS TYPED PROPERTY VALUE", "TRUE, FALSE, TRUE, FALSE"),
            ("FOR r IN $t RETURN r.a", "1; 2; 2"),
            ("FOR r IN TABLE $t WITH ORDINALITY i RETURN r.b, i", "'x', 1; 'y', 2; 'y', 3"),
            ("RETURN $t = $u, $t <> $u, $t < $u, $t = $g", "TRUE, FALSE, NULL, FALSE"),
            ("RETURN $t IS TYPED TABLE {a INT, b STRING}, $t IS TYPED TABLE {b STRING, a INT}, $t IS TYPED TABLE {a INT}, $t IS TYPED TABLE {a INT, b INT}", "TRUE, TRUE, FALSE, FALSE"),
            ("RETURN CARDINALITY($t)", "3"),
            ("GRAPH v = $g USE v MATCH (n) RETURN COUNT(*)", "2"),
            ("GRAPH v = $g USE v MATCH (n) RETURN n.x AS x NEXT USE $k MATCH (m) RETURN SUM(x), COUNT(*)", "90, 6"),
            ("LET v = $g RETURN v = (GRAPH g2)", "TRUE"),
            ("USE $t MATCH (n) RETURN n", "!22G03<22N27"),
            ("USE $n MATCH (n) RETURN n", "!22G03<22N27"),
            ("USE $none MATCH (n) RETURN n", "!42002<42N81"),
            ("FOR r IN TABLE $n RETURN r", "!22G03<22N27"),
            ("FOR r IN TABLE $g RETURN r", "!22G03<22N27"),
            ("INSERT (:P {x: $g})", "!22G03<22N27"),
            ("INSERT (:P {x: [$t]})", "!22G03<22N27"),
            ("MATCH (n:P) SET n.x = $t", "!22G03<22N27"),
            ("FOR x IN [$g, $k, $h] RETURN DISTINCT x NEXT RETURN COUNT(*)", "2"),
            ("FOR x IN [$t, $u, $g] RETURN x, COUNT(*) AS k GROUP BY x NEXT RETURN k ORDER BY k", "1; 2"),
        ]).await;
    }
}

lpg_test! {
    /// rmp #582: `$$name` in every reference position, and a value that is no
    /// reference, which changes nothing.
    async fn reference_parameters(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        graphs(&s).await;
        rows(&s, "CREATE SCHEMA /other").await;
        rows(&s, "CREATE GRAPH /other/g2 ANY").await;
        rows(&s, "CREATE GRAPH TYPE ty {(:T {x INT})}").await;
        let mut p = Parameters::new();
        for (n, v) in [
            ("g", "/public/g2"), ("rel", "g3"), ("quoted", "/public/`g2`"), ("s", "/other"),
            ("t", "/public/ty"), ("new", "/other/made"),
            ("bad", "x; DROP GRAPH g2"), ("two", "g2, g3"), ("empty", ""), ("none", "/public/none"),
            ("dash", "g2 -- x"),
        ] {
            p.insert(n.into(), string(v));
        }
        p.insert("n".into(), Value::Int(1));
        check_with(&s, &p, &[
            ("USE $$g MATCH (n) RETURN COUNT(*)", "2"),
            ("USE $$rel MATCH (n) RETURN COUNT(*)", "3"),
            ("USE $$quoted MATCH (n) RETURN COUNT(*)", "2"),
            ("AT $$s USE g2 MATCH (n) RETURN COUNT(*)", "0"),
            ("RETURN (GRAPH $$g) = (GRAPH g2)", "TRUE"),
            ("CREATE GRAPH h TYPED $$t ;; USE h INSERT (n:T {x: 1}) RETURN n.x", "1"),
            ("CREATE GRAPH h TYPED $$t ;; USE h INSERT (n:U)", "!G2000"),
            ("CREATE GRAPH TYPE t2 COPY OF $$t ;; CREATE GRAPH h TYPED t2 ;; USE h INSERT (n:T {x: 1}) RETURN n.x", "1"),
            ("CREATE GRAPH h ANY AS COPY OF $$g ;; USE h MATCH (n) RETURN SUM(n.x)", "30"),
            ("CREATE GRAPH h TYPED $$none", "!42000<42002"),
            // GQL.g4 `catalogGraphParentAndName`: what is created or dropped
            // has a name of its own; a parameter can be its schema.
            ("CREATE GRAPH $$s/made ANY ;; USE /other/made MATCH (n) RETURN COUNT(*)", "0"),
            ("DROP GRAPH $$s/g2 ;; USE /other/g2 MATCH (n) RETURN n", "!42002"),
            ("CREATE GRAPH $$new ANY", "!42001<42I06"),
            ("DROP GRAPH $$g", "!42001<42N45"),
            ("DROP GRAPH TYPE $$t", "!42001<42N45"),
            ("USE $$two MATCH (n) RETURN n", "!22G03<42001<42I06"),
            ("USE $$empty MATCH (n) RETURN n", "!22G03<42001<42N45"),
            ("USE $$n MATCH (n) RETURN n", "!22G03<22N27"),
            ("USE $$none MATCH (n) RETURN n", "!42002"),
            ("USE $$missing MATCH (n) RETURN n", "!42002<42N81"),
            ("USE $$bad MATCH (n) RETURN n", "!22G03<42001<42I06"),
            ("AT $$bad RETURN 1", "!22G03<42001<42I06"),
            ("RETURN $$g", "!42001<42I06"),
            ("LET t = TABLE $$g RETURN 1", "!42002"),
        ]).await;
        assert_eq!(int(&s, "USE g2 MATCH (n) RETURN COUNT(*) AS c").await, 2);
        rows_with(&s, "SESSION SET GRAPH $$g", p.clone()).await.unwrap();
        assert_eq!(int(&s, "MATCH (n) RETURN COUNT(*) AS c").await, 2);
        rows_with(&s, "SESSION SET SCHEMA $$s", p.clone()).await.unwrap();
        assert_eq!(int(&s, "USE g2 MATCH (n) RETURN COUNT(*) AS c").await, 0);
    }
}

lpg_test! {
    /// rmp #581: a table that a statement returned keeps its rows after it
    /// ended, in memory and in a file, and is a parameter again; a reference
    /// to a dropped graph fails with 22G11.
    async fn references_outlive_their_statement(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        graphs(&s).await;
        let q = "RETURN TABLE { FOR x IN $l RETURN x, [x, 'a'] AS y, TABLE { RETURN x AS z } AS t } AS t";
        for n in [0i64, 3, 60_000] {
            let l = Value::List((0..n).map(Value::Int).collect());
            let r = rows_with(&s, q, param("l", l)).await.unwrap();
            let Value::Table(t) = r[0][0].clone() else { panic!("{r:?}") };
            drop(r);
            assert_eq!(int(&s, "MATCH (n) RETURN COUNT(*) AS c").await, 1);
            assert_eq!(t.len(), n as u64);
            for (i, row) in t.rows().enumerate() {
                let row = row.unwrap();
                assert_eq!(row[0], Value::Int(i as i64));
                assert_eq!(row[1], Value::List([Value::Int(i as i64), string("a")].into()));
                let Value::Table(inner) = &row[2] else { panic!("{row:?}") };
                assert_eq!(inner.rows().next().unwrap().unwrap(), [Value::Int(i as i64)]);
            }
            let sum = "FOR r IN $t FOR q IN r.t RETURN COUNT(*) AS c, SUM(q.z) AS s";
            let r = rows_with(&s, sum, param("t", Value::Table(t))).await.unwrap();
            let total = if n == 0 { Value::Null } else { Value::Int(n * (n - 1) / 2) };
            assert_eq!(r, [[Value::Int(n), total]]);
        }
        let r = rows(&s, "RETURN GRAPH g2 AS g, [GRAPH g3] AS l").await;
        let g = r[0][0].clone();
        assert_eq!(s.graph_path(&g).await.unwrap(), "/public/g2");
        assert_eq!(r[0][1], Value::List([s.graph("/public/g3").await.unwrap()].into()));
        rows(&s, "DROP GRAPH g2").await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        check_with(&s, &param("g", g.clone()), &[
            ("USE $g MATCH (n) RETURN n", "!22G11"),
            ("USE $$g MATCH (n) RETURN n", "!22G11"),
            ("GRAPH x = $g USE x MATCH (n) RETURN n", "!22G11"),
            ("RETURN $g = (GRAPH g2)", "FALSE"),
        ]).await;
        assert_eq!(s.graph_path(&g).await.unwrap_err().code(), "22G11");
    }
}

lpg_test! {
    /// rmp #619: the tables that a statement holds take no descriptors,
    /// however little memory its operator may use: small ones are in memory,
    /// and the file of a larger one is open only while it is used. The
    /// storage under test refuses the 2 049th open handle.
    async fn many_tables_take_few_descriptors(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::CapBelow(16 << 20))
            .suppress(Suppress::SpillQuota);
        let db = ctx.new_database().await;
        *db.engine_handle().core().spill_quota_override.lock().expect("a lock") = Some(0);
        let s = session(&db, OWNER).await;
        let q = "RETURN TABLE { \
            FOR x IN $l RETURN x, TABLE { RETURN x AS z, $s AS s } AS t } AS t";
        for (n, bytes) in [(5_000i64, 1), (2_100, 5_000)] {
            let mut p = param("l", Value::List((0..n).map(Value::Int).collect()));
            p.insert("s".into(), string(&"s".repeat(bytes)));
            let r = rows_with(&s, q, p).await.unwrap();
            let sum = "FOR r IN $t FOR q IN r.t \
                RETURN COUNT(*) AS c, SUM(q.z) AS s, SUM(CHAR_LENGTH(q.s)) AS b";
            let r = rows_with(&s, sum, param("t", r[0][0].clone())).await.unwrap();
            let want = [n, n * (n - 1) / 2, n * bytes as i64].map(Value::Int);
            assert_eq!(r, [want]);
        }
    }
}

lpg_test! {
    /// rmp #619: a table keeps its rows after the database is closed and its
    /// files are removed, those of the tables that its rows hold included.
    async fn a_table_in_a_file_outlives_its_database(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::CapBelow(16 << 20))
            .suppress(Suppress::SpillQuota);
        let db = ctx.new_database().await;
        *db.engine_handle().core().spill_quota_override.lock().expect("a lock") = Some(0);
        let s = session(&db, OWNER).await;
        let q = "RETURN TABLE { FOR x IN $l RETURN TABLE { RETURN x AS z, $s AS s } AS t } AS t";
        let mut p = param("l", Value::List((0..300).map(Value::Int).collect()));
        let text = string(&"s".repeat(5_000));
        p.insert("s".into(), text.clone());
        let r = rows_with(&s, q, p).await.unwrap();
        let Value::Table(t) = r[0][0].clone() else { panic!("{r:?}") };
        drop((r, s));
        db.close().await.unwrap();
        for (x, row) in t.rows().enumerate() {
            let Value::Table(inner) = &row.unwrap()[0] else { panic!("no table") };
            assert!(inner.in_file());
            let row = inner.rows().next().unwrap().unwrap();
            assert_eq!(row, [Value::Int(x as i64), text.clone()]);
        }
    }
}

/// rmp #582: the authoriser is asked for the graph that a parameter names or
/// holds, and for nothing when the value is no reference.
#[test]
fn a_parameter_does_not_hide_the_graph_from_the_authoriser() {
    both(|| async {
        let dir = crate::test_support::graph_dir();
        let auth = TestAuth::new();
        let db = create(dir.path(), &auth).await;
        let owner = session(&db, OWNER).await;
        graphs(&owner).await;
        let g2 = Object::Catalog("/public/g2".into());
        auth.refuse(Some("bob"), Action::Read, Some(g2.clone()));
        auth.refuse(Some("bob"), Action::DropGraph, None);
        let bob = session(&db, "bob").await;
        let g = owner.graph("/public/g2").await.unwrap();
        for (q, p) in [
            ("USE $g MATCH (n) RETURN n.x AS x", param("g", g.clone())),
            (
                "USE $$g MATCH (n) RETURN n.x AS x",
                param("g", string("/public/g2")),
            ),
            (
                "GRAPH v = $g USE v MATCH (n) RETURN n.x AS x",
                param("g", g),
            ),
            (
                "VALUE m = VALUE { USE g2 MATCH (n) RETURN MAX(n.x) AS m } FOR i IN [1, 2] RETURN m",
                Parameters::new(),
            ),
            (
                "TABLE t = { USE g2 MATCH (n) RETURN n.x AS x } FOR r IN t RETURN r.x AS x",
                Parameters::new(),
            ),
            ("DROP GRAPH $$g/g3", param("g", string("/public"))),
        ] {
            // Its plan is cached by the owner first.
            if !q.starts_with("DROP") {
                assert_eq!(
                    rows_with(&owner, q, p.clone()).await.unwrap().len(),
                    2,
                    "{q}"
                );
            }
            let e = rows_with(&bob, q, p).await.unwrap_err();
            assert_eq!(e.code(), "42NFF", "{q}: {e}");
        }
        let r = rows_with(
            &bob,
            "USE $$g MATCH (n) RETURN n.x AS x",
            param("g", string("g3")),
        )
        .await;
        assert_eq!(r.unwrap().len(), 3);
        drop((owner, bob));
        db.close().await.unwrap();
    });
}

/// rmp #581: tables in files pass through the operators that keep rows, and
/// no file is left.
#[test]
fn spilled_tables_pass_through_every_operator() {
    both(|| async {
        let dir = crate::test_support::graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let db = create_with(dir.path(), &TestAuth::new(), &sink, 6 << 20).await;
        let s = session(&db, OWNER).await;
        let n = 20_000i64;
        let l = Value::List((0..n).map(Value::Int).collect());
        let sum = n * (n - 1) / 2;
        let before = sink.snapshot();
        let tables = "FOR k IN [3, 1, 2, 1] LET t = TABLE { \
                      FOR x IN $l RETURN x * k AS z, 'a text that makes each row longer' AS y }";
        for (rest, want) in [
            ("RETURN DISTINCT t NEXT RETURN COUNT(*) AS c", vec![vec![3]]),
            (
                "RETURN t, COUNT(*) AS c GROUP BY t NEXT FOR r IN t RETURN c, SUM(r.z) AS s \
                 NEXT RETURN c, s ORDER BY s",
                // The tables of 2 and of 3 times `x` are one group each.
                vec![vec![1, 5 * sum], vec![2, sum]],
            ),
            (
                "RETURN k, t ORDER BY k DESC LIMIT 2 NEXT FOR r IN t RETURN k, SUM(r.z) AS s \
                 NEXT RETURN k, s ORDER BY k",
                vec![vec![2, 2 * sum], vec![3, 3 * sum]],
            ),
        ] {
            let q = format!("{tables} {rest}");
            let got = rows_with(&s, &q, param("l", l.clone())).await.unwrap();
            let mut got: Vec<Vec<i64>> = got
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|v| {
                            if let Value::Int(i) = v {
                                *i
                            } else {
                                panic!("{v:?}")
                            }
                        })
                        .collect()
                })
                .collect();
            got.sort_unstable();
            assert_eq!(got, want, "{rest}");
        }
        let written = sink.snapshot().since(&before).counter(SPILL_BYTES);
        assert!(written > 0, "no table was written to a file");
        drop(s);
        let tmp = dir.path().join(crate::storage::spill::TMP);
        let left = std::fs::read_dir(tmp).map_or(0, Iterator::count);
        assert_eq!(left, 0, "files left");
        db.close().await.unwrap();
    });
}

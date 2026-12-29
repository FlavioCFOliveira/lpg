//! The acceptance criteria of the value tasks (rmp #506, #566, #581, #582,
//! #584 and #589) that no other test of this module states as written.

use rand::RngExt;
use rand::seq::SliceRandom;

use super::*;
use crate::PlanDescription;
use crate::obs::names::store_size::SPILL_BYTES;
use crate::test_support::env::Suppress;
use crate::test_support::{TestContext, lpg_test};
use crate::types::value_type::ValueType;

/// A database that refuses no memory at random and has no extreme cap: the
/// answers are under test.
async fn new_database(ctx: &mut TestContext) -> Database {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    ctx.new_database().await
}

lpg_test! {
    /// #506: the statement of the report makes a type that holds on write.
    async fn a_list_property_type(ctx) {
        let db = new_database(ctx).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE OR REPLACE GRAPH TYPE ty AS {(:P {x LIST<INT>})}").await;
        // Twice: the second one replaces it.
        rows(&s, "CREATE OR REPLACE GRAPH TYPE ty AS {(:P {x LIST<INT>})}").await;
        rows(&s, "CREATE GRAPH g TYPED ty").await;
        check(&s, &[
            ("USE g INSERT (p:P {x: [1, 2]}) RETURN p.x", "[1, 2]"),
            ("USE g INSERT (p:P {x: []}) RETURN p.x", "[]"),
            ("USE g INSERT (:P {x: ['a']})", "!G2000"),
            ("USE g INSERT (:P {x: 1})", "!G2000"),
            ("USE g INSERT (p:P {x: [1]}) SET p.x = ['a']", "!G2000"),
        ]).await;
    }
}

/// The text of a union of `members`.
fn text(members: &[ValueType]) -> String {
    ValueType::union(members.iter().cloned()).to_string()
}

lpg_test! {
    /// #566: the text of a union does not depend on the order of its members.
    fn a_union_has_one_text(ctx) {
        use super::unions::drawn;
        let rng = ctx.rng();
        for _ in 0..2_000 {
            let mut members: Vec<ValueType> =
                (0..rng.random_range(2..6)).map(|_| drawn(rng, 2)).collect();
            let one = text(&members);
            members.shuffle(rng);
            assert_eq!(text(&members), one, "{members:?}");
        }
    }
}

/// #581: a table above the memory completes within the cap, by a file that is
/// gone when it ends.
#[test]
fn a_table_larger_than_the_memory() {
    const CAP: u64 = 6 << 20;
    both(|| async {
        let dir = crate::test_support::graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let db = create_with(dir.path(), &TestAuth::new(), &sink, CAP).await;
        let s = session(&db, OWNER).await;
        let n = 20_000i64;
        let l = Value::List((0..n).map(Value::Int).collect());
        let before = sink.snapshot();
        let q = "FOR r IN TABLE { FOR x IN $l FOR k IN [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] \
                 RETURN x * k AS z, 'a text that makes each row longer' AS y } \
                 RETURN COUNT(*) AS c, SUM(r.z) AS s";
        let got = rows_with(&s, q, param("l", l)).await.unwrap();
        let sum = 55 * (n * (n - 1) / 2);
        assert_eq!(got, [[Value::Int(10 * n), Value::Int(sum)]]);
        let written = sink.snapshot().since(&before).counter(SPILL_BYTES);
        // The table alone is larger than the cap.
        assert!(written > CAP, "{written} bytes in files");
        let engine = db.engine_handle();
        let acc = engine.accountant();
        assert_eq!(acc.cap(), CAP);
        assert!(acc.peak() <= CAP, "peak {}", acc.peak());
        let tmp = dir.path().join(crate::storage::spill::TMP);
        let left = std::fs::read_dir(tmp).map_or(0, Iterator::count);
        assert_eq!(left, 0, "files left");
        drop((engine, s));
        db.close().await.unwrap();
    });
}

lpg_test! {
    /// #582: a hostile value of a parameter in `DROP GRAPH` drops nothing.
    /// GQL.g4 `catalogGraphParentAndName` takes no parameter as the name of
    /// the graph, so `DROP GRAPH $$g` fails with 42001 whatever the value; as
    /// the schema of the graph, the value fails with 22G03.
    async fn a_hostile_value_drops_nothing(ctx) {
        let db = new_database(ctx).await;
        let s = session(&db, OWNER).await;
        for g in ["x", "y"] {
            rows(&s, &format!("CREATE GRAPH {g} ANY")).await;
            rows(&s, &format!("USE {g} INSERT (:P)")).await;
        }
        for value in ["x; DROP GRAPH y", "x DROP GRAPH y", "/public; DROP GRAPH y", "/public/x DROP GRAPH y"] {
            let p = param("g", string(value));
            for (q, want) in [
                ("DROP GRAPH $$g", "42001"),
                ("DROP GRAPH IF EXISTS $$g", "42001"),
                ("DROP GRAPH $$g/x", "22G03"),
                ("DROP GRAPH IF EXISTS $$g/x", "22G03"),
                ("USE $$g MATCH (n) RETURN n", "22G03"),
            ] {
                // Outside a transaction: what it dropped would be committed.
                let e = rows_with(&s, q, p.clone()).await.unwrap_err();
                assert_eq!(e.code(), want, "{q} with {value}: {e}");
            }
        }
        for g in ["x", "y"] {
            assert_eq!(int(&s, &format!("USE {g} MATCH (n) RETURN COUNT(*) AS c")).await, 1, "{g}");
        }
        rows_with(&s, "DROP GRAPH $$g/x", param("g", string("/public"))).await.unwrap();
        let e = rows_with(&s, "USE x MATCH (n) RETURN n", Parameters::new()).await.unwrap_err();
        assert_eq!(e.code(), "42002");
    }
}

lpg_test! {
    /// #582: the cause of a text that is not one reference names what is too
    /// much (42I06), and the end only where something is missing (42N45).
    async fn the_cause_of_a_text_that_is_not_a_reference(ctx) {
        let db = new_database(ctx).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        for (value, want) in [
            // GQL.g4 `catalogObjectParentReference`: the `/` before the name
            // may be left out.
            ("/public g2", "0"),
            ("g2 g3", "!22G03<42001<42I06"),
            ("g2 g3 g4", "!22G03<42001<42I06"),
            ("g2, g3", "!22G03<42001<42I06"),
            ("/public/g2 g3 g4", "!22G03<42001<42I06"),
            ("/public/", "!22G03<42001<42N45"),
            ("..", "!22G03<42001<42N45"),
        ] {
            let got = outcome(&s, "USE $$g MATCH (n) RETURN COUNT(*)", &param("g", string(value))).await;
            assert_eq!(got, want, "{value}");
        }
        check(&s, &[
            ("DROP GRAPH g2 g3", "!42001<42I06"),
            ("DROP GRAPH /public/", "!42001<42N45"),
        ]).await;
    }
}

/// The rows that the scans of nodes below `d` gave.
fn scanned(d: &PlanDescription) -> u64 {
    let own = match &d.profile {
        Some(p) if d.name.starts_with("NodeBy") || d.name == "AllNodesScan" => p.rows,
        _ => 0,
    };
    own + d.children.iter().map(scanned).sum::<u64>()
}

lpg_test! {
    /// #584: PROFILE shows that the query of a definition runs once.
    async fn the_query_of_a_definition_runs_once(ctx) {
        let db = new_database(ctx).await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1}), (:P {x: 2}), (:P {x: 3})").await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        rows(&s, "USE g2 INSERT (:P {x: 10}), (:Q)").await;
        check(&s, &[("GRAPH g = /public/g2 USE g MATCH (n) RETURN COUNT(*) AS c", "2")]).await;
        let t = "TABLE t = { MATCH (p:P) RETURN p.x AS x }";
        for (q, sum, scans) in [
            (format!("{t} FOR r IN TABLE t RETURN SUM(r.x) AS s"), 6, 3),
            (format!("{t} FOR k IN [1, 2, 3, 4] FOR r IN TABLE t RETURN SUM(r.x) AS s"), 24, 3),
            (format!("{t} FOR r IN t FOR q IN t RETURN SUM(r.x) AS s"), 18, 3),
            // The direct sum, and a query that runs for each row.
            ("MATCH (p:P) RETURN SUM(p.x) AS s".into(), 6, 3),
            ("FOR k IN [1, 2, 3, 4] CALL (k) { MATCH (p:P) RETURN SUM(p.x + k - k) AS x } RETURN SUM(x) AS s".into(), 24, 12),
        ] {
            let mut stream = s.profile(&q, Parameters::new()).await.unwrap();
            let row = stream.next().await.unwrap().expect("one row");
            assert_eq!(row, [Value::Int(sum)], "{q}");
            assert!(stream.next().await.unwrap().is_none(), "{q}");
            let plan = stream.summary().unwrap().profile.clone().expect("a profiled plan");
            assert_eq!(scanned(&plan), scans, "{q}: {plan:#?}");
        }
    }
}

lpg_test! {
    /// #589: in random graphs, `<` on paths is a total order, and that of
    /// `ORDER BY`: the paths in the order of the query are compared two by
    /// two, and no result is NULL.
    async fn paths_of_random_graphs_have_a_total_order(ctx) {
        let db = new_database(ctx).await;
        let s = session(&db, OWNER).await;
        let mut compared = 0;
        for _ in 0..12 {
            let rng = ctx.rng();
            let nodes = rng.random_range(1..5);
            let mut parts: Vec<String> = (0..nodes).map(|i| format!("(n{i}:S)")).collect();
            for _ in 0..rng.random_range(1..7) {
                let (a, b) = (rng.random_range(0..nodes), rng.random_range(0..nodes));
                let ty = ["L", "M"][rng.random_range(0..2)];
                parts.push(if rng.random_bool(0.7) {
                    format!("(n{a})-[:{ty}]->(n{b})")
                } else {
                    format!("(n{a})~[:{ty}]~(n{b})")
                });
            }
            let insert = format!("INSERT {}", parts.join(", "));
            rows(&s, &insert).await;
            let paths = rows(&s, "MATCH p = (:S)-[]-{0,3}(:S) RETURN DISTINCT p ORDER BY p LIMIT 60").await;
            let paths: Vec<Value> = paths.into_iter().map(|mut r| r.remove(0)).collect();
            let n = paths.len() as i64;
            assert!(n >= nodes, "{insert}");
            let q = "FOR p IN $l WITH ORDINALITY i FOR q IN $l WITH ORDINALITY j \
                     FILTER (p < q) = (i < j) AND (p <= q) = (i <= j) AND (p > q) = (i > j) \
                     AND (p >= q) = (i >= j) AND (p = q) = (i = j) RETURN COUNT(*) AS c";
            let got = rows_with(&s, q, param("l", Value::List(paths.into()))).await.unwrap();
            assert_eq!(got, [[Value::Int(n * n)]], "{insert}");
            compared += n * n;
            rows(&s, "MATCH (n) DETACH DELETE n").await;
        }
        assert!(compared > 1_000, "{compared} pairs");
    }
}

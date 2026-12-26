//! The `AT` clause of a procedure body (GP16; rmp #585).

use super::*;
use crate::test_support::r#gen::names;
use crate::test_support::lpg_test;

/// `USE g` counts its nodes.
const COUNT: &str = "USE g MATCH (n) RETURN COUNT(*) AS c";

/// Schemas `/a`, `/b` and `/d/c`, each with a graph `g` of 1, 2 and 3 nodes;
/// the home schema's has 4, and the home graph 5.
async fn fixture(db: &Database) -> Session {
    let s = session(db, OWNER).await;
    s.create_directory("/d").await.unwrap();
    for (schema, n) in [("/a", 1), ("/b", 2), ("/d/c", 3), ("/public", 4)] {
        if schema != "/public" {
            rows(&s, &format!("CREATE SCHEMA {schema}")).await;
        }
        rows(&s, &format!("CREATE GRAPH {schema}/g ANY")).await;
        rows(
            &s,
            &format!(
                "USE {schema}/g FOR i IN {:?} INSERT (:N {{i: i}})",
                (1..=n).collect::<Vec<i32>>()
            ),
        )
        .await;
    }
    rows(&s, "FOR i IN [1, 2, 3, 4, 5] INSERT (:N {i: i})").await;
    s
}

lpg_test! {
    /// Every form of schema reference, and what it resolves against: the
    /// schema around it, which is that of the outer `AT`, else the session's.
    async fn each_form_of_schema_reference(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = fixture(&db).await;
        for (session_schema, at, n) in [
            ("/public", "/a", 1),
            ("/public", "/d/c", 3),
            ("/public", "../a", 1),
            ("/public", "../d/c", 3),
            ("/public", "HOME_SCHEMA", 4),
            ("/public", "CURRENT_SCHEMA", 4),
            ("/public", ".", 4),
            ("/a", ".", 1),
            ("/a", "HOME_SCHEMA", 4),
            ("/a", "CURRENT_SCHEMA", 1),
            ("/a", "../b", 2),
            ("/d/c", "../../b", 2),
            ("/d/c", "../c", 3),
        ] {
            rows(&s, &format!("SESSION SET SCHEMA {session_schema}")).await;
            for _ in 0..2 {
                assert_eq!(int(&s, &format!("AT {at} {COUNT}")).await, n, "{session_schema}: AT {at}");
            }
            // It changes neither the session nor the working graph.
            let own = [("/public", 4), ("/a", 1), ("/d/c", 3)].iter().find(|x| x.0 == session_schema).unwrap().1;
            assert_eq!(int(&s, COUNT).await, own);
            assert_eq!(int(&s, &format!("AT {at} MATCH (n) RETURN COUNT(*) AS c")).await, 5);
        }
        rows(&s, "SESSION RESET").await;
        assert_eq!(rows_with(&s, &format!("AT $$s {COUNT}"), param("s", string("/b"))).await.unwrap(), [[Value::Int(2)]]);
        assert_eq!(rows_with(&s, &format!("AT $$s {COUNT}"), param("s", string("/d/c"))).await.unwrap(), [[Value::Int(3)]]);
        for at in ["/", "/none", "/d", "/a/g", "../none", "../../a", "../../../a"] {
            let e = error(&s, &format!("AT {at} {COUNT}")).await;
            assert_eq!(e.code(), "42002", "AT {at}: {e}");
            assert!(e.position().is_some(), "AT {at}");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A nested body has the schema of the body around it unless it has its
    /// own, and the names after it resolve as before it. Definitions come
    /// after the clause. The current-time zone, and the working graph, do not
    /// change.
    async fn nested_bodies(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = fixture(&db).await;
        let row = |x: &[i64]| vec![x.iter().copied().map(Value::Int).collect::<Vec<_>>()];
        for (q, want) in [
            ("AT /a CALL { AT /b USE g MATCH (n) RETURN COUNT(*) AS b } RETURN b NEXT USE g MATCH (n) RETURN b, COUNT(*) AS a GROUP BY b", row(&[2, 1])),
            ("AT /a CALL { USE g MATCH (n) RETURN COUNT(*) AS b } RETURN b NEXT USE g MATCH (n) RETURN b, COUNT(*) AS a GROUP BY b", row(&[1, 1])),
            ("AT /a CALL { AT ../b CALL { AT ../d/c USE g MATCH (n) RETURN COUNT(*) AS c } RETURN c NEXT USE g MATCH (n) RETURN c, COUNT(*) AS b GROUP BY c } RETURN c, b NEXT USE g MATCH (n) RETURN c, b, COUNT(*) AS a GROUP BY c, b", row(&[3, 2, 1])),
            ("AT /b LET x = VALUE { AT /a USE g MATCH (n) RETURN COUNT(*) AS c }, y = VALUE { USE g MATCH (n) RETURN COUNT(*) AS c } RETURN x, y", row(&[1, 2])),
            ("AT /b GRAPH h = g USE h MATCH (n) RETURN COUNT(*) AS c", row(&[2])),
            ("AT /b GRAPH h = g AT /a USE h MATCH (n) RETURN COUNT(*) AS c", vec![]),
            ("AT /a USE g MATCH (n) RETURN COUNT(*) AS a NEXT USE g MATCH (n) RETURN a, COUNT(*) AS b GROUP BY a", row(&[1, 1])),
            ("AT /b USE g MATCH (n) RETURN COUNT(*) AS c UNION ALL USE ../a/g MATCH (n) RETURN COUNT(*) AS c", vec![vec![Value::Int(2)], vec![Value::Int(1)]]),
            ("AT /b RETURN EXISTS { AT /a USE g MATCH (n {i: 2}) } AS x, EXISTS { USE g MATCH (n {i: 2}) } AS y", vec![vec![Value::Bool(false), Value::Bool(true)]]),
        ] {
            if want.is_empty() {
                assert_eq!(error(&s, q).await.code(), "42001", "{q}");
                continue;
            }
            assert_eq!(rows(&s, q).await, want, "{q}");
            assert_eq!(int(&s, COUNT).await, 4, "after {q}");
        }
        // After an error in a body, in it and after it.
        for q in [
            "AT /a CALL { AT /b USE none MATCH (n) RETURN n } RETURN 1 AS x",
            "AT /a CALL { AT /b USE g MATCH (n) RETURN m } RETURN 1 AS x",
        ] {
            let e = error(&s, q).await;
            assert_eq!((e.code(), e.record().current_schema()), ("42002", "/b"), "{q}");
            assert_eq!(int(&s, COUNT).await, 4, "after {q}");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Catalog statements under `AT`: relative names lie in its schema, also
    /// names of types and sources; and a plan cached before the names moved is
    /// not used after.
    async fn catalog_statements_under_at(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = fixture(&db).await;
        let name = loop {
            let n = names::name(ctx.rng());
            if !n.contains('/') && n != "g" && n != "u" {
                break names::quote(&n);
            }
        };
        rows(&s, &format!("AT /a CREATE GRAPH {name} ANY AS COPY OF g")).await;
        assert_eq!(int(&s, &format!("USE /a/{name} MATCH (n) RETURN COUNT(*) AS c")).await, 1);
        assert_eq!(error(&s, &format!("USE {name} MATCH (n) RETURN n")).await.code(), "42002");
        rows(&s, "AT /b CREATE GRAPH TYPE t AS {(:N {i INT})} CREATE GRAPH u :: t AS COPY OF g").await;
        assert_eq!(int(&s, "AT /b USE u MATCH (n) RETURN COUNT(*) AS c").await, 2);
        assert_eq!(int(&s, "USE /b/u MATCH (n) RETURN COUNT(*) AS c").await, 2);
        rows(&s, "AT /a CREATE GRAPH u LIKE ../b/u").await;
        let e = error(&s, "AT /a USE u INSERT (:Q)").await;
        assert_eq!(e.code(), "G2000", "{e}");
        // The same text, and another graph under the name.
        let q = "AT /a USE g MATCH (n) RETURN COUNT(*) AS c";
        assert_eq!(int(&s, q).await, 1);
        rows(&s, "AT /a DROP GRAPH g CREATE GRAPH g ANY").await;
        assert_eq!(int(&s, q).await, 0);
        rows(&s, "AT /a DROP GRAPH IF EXISTS g").await;
        let e = error(&s, q).await;
        assert_eq!((e.code(), e.record().current_schema()), ("42002", "/a"));
        assert_eq!(int(&s, COUNT).await, 4);
        for q in ["AT /none CREATE GRAPH x ANY", "AT /none RETURN 1 AS x"] {
            assert_eq!(error(&s, q).await.code(), "42002", "{q}");
        }
        db.close().await.unwrap();
    }
}

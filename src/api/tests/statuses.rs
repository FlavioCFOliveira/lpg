//! GQL-status objects and diagnostic records (GA08; rmp #591), through the
//! Rust API. The same objects over Bolt are in `src/bolt/server/statuses.rs`.

use super::*;
use crate::Limits;
use crate::gqlstatus::StatusObject;
use crate::proc::{ReadContext, ReadProcedure, Rows, Signature};
use crate::query::exec::Params;
use crate::test_support::lpg_test;

fn codes(all: &[StatusObject]) -> Vec<&'static str> {
    all.iter().map(|o| o.status().code()).collect()
}

/// Checks what is true of every summary, and returns its codes in order.
fn checked(q: &str, x: &crate::Summary, operation: (&str, i32), schema: &str) -> Vec<&'static str> {
    let all = codes(&x.statuses);
    assert_eq!(all[0], x.gqlstatus.code(), "{q}: the primary status");
    for o in &x.statuses {
        let r = o.record();
        assert_eq!((r.operation(), r.operation_code()), operation, "{q}");
        assert_eq!(r.current_schema(), schema, "{q}");
        assert_eq!(o.description(), o.status().description(), "{q}");
    }
    let mut once = all.clone();
    once.sort_unstable();
    once.dedup();
    assert_eq!(once.len(), all.len(), "{q}: a condition twice: {all:?}");
    all
}

const QUERY: (&str, i32) = ("QUERY STATEMENT", 5);

lpg_test! {
    /// Each warning is there once per statement, whatever the number of rows
    /// that raise it, after no data and before success.
    async fn warnings_and_their_order(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "FOR i IN [1, 2, 3, 4, 5, 6, 7, 8] INSERT (:P {i: i, x: CASE WHEN i > 5 THEN i END})").await;
        let cut = "CAST('ab   ' AS STRING(3))";
        for (q, want) in [
            ("MATCH (p:P) RETURN SUM(p.x) AS s".to_string(), vec!["01G11", "00000"]),
            ("MATCH (p:P) RETURN SUM(p.i) AS s".into(), vec!["00000"]),
            ("MATCH (p:P) RETURN COUNT(p.x) AS s".into(), vec!["01G11", "00000"]),
            ("MATCH (p:P) RETURN COUNT(*) AS s".into(), vec!["00000"]),
            ("MATCH (p:P) RETURN p.i AS i, SUM(p.x) AS s, MIN(p.x) AS m, COLLECT_LIST(p.x) AS l GROUP BY i".into(), vec!["01G11", "00000"]),
            (format!("MATCH (p:P) RETURN {cut} AS c"), vec!["01004", "00000"]),
            ("MATCH (p:None) RETURN SUM(p.x) AS s".into(), vec!["00000"]),
            ("MATCH (p:None) RETURN p.x AS s".into(), vec!["02000"]),
            ("MATCH (p:P) RETURN SUM(p.x) AS s NEXT FILTER s < 0 RETURN s".into(), vec!["02000", "01G11"]),
            // It reads no row, so it aggregates none.
            ("MATCH (p:P) RETURN SUM(p.x) AS s LIMIT 0".into(), vec!["02000"]),
        ] {
            for _ in 0..2 {
                let x = summary(&s, &q).await;
                assert_eq!(checked(&q, &x, QUERY, "/public"), want, "{q}");
            }
        }
        // The warning does not change the result: the sum of 6, 7 and 8.
        assert_eq!(int(&s, "MATCH (p:P) RETURN SUM(p.x) AS s").await, 21);
        // Two warnings of one statement: both, before success and after no data.
        for (end, first, last) in [("", None, Some("00000")), (" NEXT FILTER s < 0 RETURN s", Some("02000"), None)] {
            let q = format!("MATCH (p:P) RETURN SUM(p.x) AS s, MAX({cut}) AS c{end}");
            let x = summary(&s, &q).await;
            let mut all = checked(&q, &x, QUERY, "/public");
            if let Some(f) = first {
                assert_eq!(all.remove(0), f, "{q}");
            }
            if let Some(l) = last {
                assert_eq!(all.pop(), Some(l), "{q}");
            }
            all.sort_unstable();
            assert_eq!(all, ["01004", "01G11"], "{q}");
        }
        // A statement without a result.
        let data = ("DATA-MODIFYING STATEMENT", 4);
        let q = "MATCH (p:P) LET s = VALUE {MATCH (q:P) RETURN SUM(q.x) AS s} INSERT (:Q {s: s})";
        assert_eq!(checked(q, &summary(&s, q).await, data, "/public"), ["01G11", "00001"]);
        let q = "INSERT (:Q)";
        assert_eq!(checked(q, &summary(&s, q).await, data, "/public"), ["00001"]);
        let catalog = ("CATALOG-MODIFYING STATEMENT", 3);
        for (q, want) in [
            ("DROP GRAPH IF EXISTS none", vec!["01G03", "00001"]),
            ("DROP GRAPH TYPE IF EXISTS none", vec!["01G04", "00001"]),
            ("DROP GRAPH IF EXISTS none DROP GRAPH IF EXISTS none2", vec!["01G03", "00001"]),
            ("CREATE GRAPH g ANY", vec!["00001"]),
            ("CREATE GRAPH IF NOT EXISTS g ANY", vec!["00001"]),
            ("DROP GRAPH IF EXISTS g", vec!["00001"]),
        ] {
            assert_eq!(checked(q, &summary(&s, q).await, catalog, "/public"), want, "{q}");
        }
        for (q, op) in [
            ("SESSION SET VALUE $a = 1", ("SESSION COMMAND", 1)),
            ("START TRANSACTION", ("TRANSACTION COMMAND", 2)),
            ("COMMIT", ("TRANSACTION COMMAND", 2)),
        ] {
            assert_eq!(checked(q, &summary(&s, q).await, op, "/public"), ["00001"], "{q}");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// An aggregation that spills, by groups and by distinct values, raises
    /// the same one status.
    async fn a_spilled_aggregation_over_nulls(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        let l = Value::List((0..60_000).map(Value::Int).collect());
        rows_with(&s, "FOR i IN $l INSERT (:N {i: i, x: CASE WHEN i = 59999 THEN NULL ELSE i END, s: 'some bytes for each group ' || CAST(i AS STRING)})", param("l", l)).await.unwrap();
        s.set_limits(Limits { memory: Some(4 << 20), ..Limits::default() });
        for q in [
            "MATCH (n:N) RETURN n.s AS s, SUM(n.x) AS x GROUP BY s NEXT RETURN COUNT(*) AS c",
            "MATCH (n:N) RETURN COUNT(DISTINCT n.x) AS c",
        ] {
            let x = summary(&s, q).await;
            assert_eq!(checked(q, &x, QUERY, "/public"), ["01G11", "00000"], "{q}");
        }
        let q = "MATCH (n:N) RETURN n.s AS s, SUM(n.i) AS x GROUP BY s NEXT RETURN COUNT(*) AS c";
        assert_eq!(checked(q, &summary(&s, q).await, QUERY, "/public"), ["00000"]);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A failure after a warning keeps the warning as an additional object;
    /// `CURRENT_SCHEMA` and the position are those of the place that failed.
    async fn a_failure_and_its_record(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE SCHEMA /a CREATE SCHEMA /b").await;
        rows(&s, "INSERT (:P {x: 0}), (:P)").await;
        let q = "MATCH (p:P) RETURN SUM(p.x) AS s NEXT RETURN 1 / s AS d";
        let e = error(&s, q).await;
        assert_eq!((e.code(), codes(e.additional())), ("22012", vec!["01G11"]), "{e}");
        assert_eq!(e.additional()[0].record().operation(), "QUERY STATEMENT");
        let e = error(&s, "RETURN 1 / 0 AS d").await;
        assert_eq!(codes(e.additional()), Vec::<&str>::new());

        // The place: line, column and offset of the name.
        let at = |q: &str, name: &str| q.find(name).unwrap();
        for (set, q, name, schema, op) in [
            ("SESSION RESET", "RETURN\n  missing AS x", "missing", "/public", "QUERY STATEMENT"),
            ("SESSION RESET", "AT /a\nRETURN missing AS x", "missing", "/a", "QUERY STATEMENT"),
            ("SESSION SET SCHEMA /a", "RETURN missing AS x", "missing", "/a", "QUERY STATEMENT"),
            ("SESSION SET SCHEMA /a", "AT /b INSERT (:P {x: missing})", "missing", "/b", "DATA-MODIFYING STATEMENT"),
            ("SESSION RESET SCHEMA", "RETURN 'é', missing AS x", "missing", "/public", "QUERY STATEMENT"),
            ("SESSION RESET", "AT /a CALL { AT /b RETURN missing AS y } RETURN y", "missing", "/b", "QUERY STATEMENT"),
        ] {
            rows(&s, set).await;
            let e = error(&s, q).await;
            let (r, p) = (e.record(), e.position().unwrap());
            assert_eq!((e.code(), r.current_schema(), r.operation()), ("42002", schema, op), "{q}: {e}");
            assert_eq!(r.position(), Some(p), "{q}");
            assert_eq!(p, crate::error::Position::of(q, at(q, name)), "{q}");
        }
        rows(&s, "SESSION RESET").await;
        // A text that is no program names no operation, but the schema.
        let e = error(&s, "RETURN RETURN").await;
        assert_eq!((e.code(), e.record().operation(), e.record().operation_code()), ("42001", "", 0));
        // A failure at run time under `AT`.
        let e = error(&s, "AT /a RETURN 1 / 0 AS x").await;
        assert_eq!((e.code(), e.record().current_schema()), ("22012", "/a"));
        // Neither the text nor a value is in a record.
        for q in ["RETURN CAST('secret-value' AS INT) AS x", "RETURN 1 AS x, secret-value AS y", "RETURN secret-value RETURN"] {
            let e = error(&s, q).await;
            assert!(!format!("{:?}", e.record()).contains("secret"), "{q}");
            for o in e.additional() {
                assert!(!format!("{o:?}").contains("secret"), "{q}");
            }
        }
        db.close().await.unwrap();
    }
}

struct Runs(&'static str);

impl ReadProcedure for Runs {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        let r = cx.query(self.0, &Params::new())?;
        Ok(Box::new(r.into_iter().map(Ok)))
    }
}

lpg_test! {
    /// The warnings of a procedure's statement reach the caller's summary,
    /// once with the caller's own, and stay when a later step fails.
    async fn warnings_of_a_nested_statement(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        for (name, gql) in [
            ("t.holes", "MATCH (p:P) RETURN SUM(p.x) AS x"),
            ("t.fails", "MATCH (p:P) RETURN SUM(p.x) AS s NEXT RETURN 1 / s AS x"),
            ("t.clean", "RETURN 1 AS x"),
        ] {
            db.register_procedure(Signature::new(name, vec![], &["x"]), Arc::new(Runs(gql))).unwrap();
        }
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 0}), (:P)").await;
        for (q, want) in [
            ("CALL t.clean()", vec!["00000"]),
            ("CALL t.holes()", vec!["01G11", "00000"]),
            ("CALL t.holes() YIELD x MATCH (p:P) RETURN SUM(p.x) + MAX(x) AS y", vec!["01G11", "00000"]),
        ] {
            assert_eq!(checked(q, &summary(&s, q).await, QUERY, "/public"), want, "{q}");
        }
        let e = error(&s, "CALL t.fails()").await;
        assert_eq!((e.code(), codes(e.additional())), ("22012", vec!["01G11"]), "{e}");
        db.close().await.unwrap();
    }
}

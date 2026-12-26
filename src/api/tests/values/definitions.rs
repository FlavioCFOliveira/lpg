//! Binding variable definitions: rmp #584.

use super::*;
use crate::proc::{Function, ReadContext};
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

/// `tick(x)`: `x`, counting its calls.
#[derive(Default)]
struct Tick(AtomicUsize);

impl Function for Tick {
    fn call(&self, _: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(args[0].clone())
    }
}

lpg_test! {
    /// Scope, order and types of definitions, in each body.
    async fn definitions(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1}), (:P {x: 2}), (:P {x: 3})").await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        rows(&s, "USE g2 INSERT (:P {x: 10}), (:P {x: 20})").await;
        check(&s, &[
            ("VALUE x = 2 VALUE y = x * 3 RETURN y", "6"),
            ("VALUE y = x VALUE x = 1 RETURN y", "!42002<42N62"),
            ("VALUE x = 1 TABLE x = { RETURN 1 AS a } RETURN x", "!42000"),
            ("VALUE x = 1 RETURN *", "!42000"),
            ("VALUE x = 1 LET y = 2 RETURN *", "2"),
            ("VALUE x = 1 LET x = 2 RETURN x", "!42000"),
            ("VALUE x = 1 MATCH (x) RETURN x", "!42000"),
            ("VALUE x = 1 FOR x IN [1] RETURN x", "!42000"),
            ("VALUE x = 5 RETURN x AS x", "5"),
            // Across NEXT, aggregations and composite queries.
            ("VALUE x = 10 MATCH (p:P) RETURN SUM(p.x) AS s NEXT RETURN s + x AS t NEXT RETURN t, x", "16, 10"),
            ("VALUE x = 10 MATCH (p:P) RETURN x, COUNT(*) AS k GROUP BY x", "10, 3"),
            ("VALUE x = 10 RETURN x AS a UNION ALL RETURN x + 1 AS a", "10; 11"),
            ("VALUE x = 2 MATCH (p:P WHERE p.x = x) RETURN p.x", "2"),
            ("VALUE x = 2 MATCH (p:P {x: x}) RETURN p.x", "2"),
            ("VALUE x = 2 MATCH (p:P) WHERE EXISTS { MATCH (q:P) WHERE q.x = p.x + x } RETURN p.x", "1"),
            ("VALUE x = 1 MATCH (p:P) RETURN p.x ORDER BY -p.x * x LIMIT 1", "3"),
            ("VALUE l = [3, 1] FOR i IN l MATCH (p:P {x: i}) RETURN p.x", "3; 1"),
            ("VALUE x = 5 MATCH (p:P {x: 1}) SET p.x = x RETURN p.x", "5"),
            ("VALUE x = 5 INSERT (p:N {x: x}) RETURN p.x", "5"),
            // Subqueries.
            ("VALUE v = VALUE { MATCH (p:P) RETURN MAX(p.x) AS m } MATCH (p:P) WHERE p.x = v RETURN p.x", "3"),
            ("VALUE v = VALUE { MATCH (p:Z) RETURN p.x AS m } RETURN v", "NULL"),
            ("VALUE v = VALUE { MATCH (p:P) RETURN p.x AS m } RETURN v", "!22000"),
            ("VALUE v = EXISTS { MATCH (p:Z) } RETURN v", "FALSE"),
            // Definitions of nested bodies, once per row.
            ("MATCH (p:P) CALL (p) { VALUE y = p.x * 2 RETURN y } RETURN p.x, y ORDER BY y", "1, 2; 2, 4; 3, 6"),
            ("VALUE x = 1 CALL { VALUE y = x + 1 RETURN y } RETURN y", "2"),
            ("VALUE x = 1 CALL { VALUE x = 7 RETURN x AS y } RETURN x, y", "!42000"),
            ("MATCH (p:P) RETURN p.x, VALUE { VALUE y = p.x MATCH (q:P) WHERE q.x < y RETURN COUNT(*) AS c } AS c ORDER BY p.x", "1, 0; 2, 1; 3, 2"),
            // Tables.
            ("TABLE t = { MATCH (p:P) RETURN p.x AS x } FOR r IN TABLE t RETURN SUM(r.x)", "6"),
            ("TABLE t = { MATCH (p:P) RETURN p.x AS x } TABLE u = t FOR r IN u RETURN SUM(r.x)", "6"),
            ("BINDING TABLE t :: TABLE {x INT} = { MATCH (p:P) RETURN p.x AS x } RETURN CARDINALITY(t)", "3"),
            ("TABLE t :: BINDING TABLE {x STRING(1)} = { RETURN 'a' AS x } FOR r IN t RETURN r.x", "'a'"),
            ("TABLE t TYPED TABLE {y INT} = { RETURN 1 AS x } RETURN t", "!22G03"),
            ("TABLE t = { MATCH (p:P) RETURN p.x AS x } MATCH (p:P) SET p.x = 0 RETURN 1 AS a NEXT FOR r IN t RETURN DISTINCT r.x ORDER BY r.x", "1; 2; 3"),
            ("VALUE x = 1 FOR r IN TABLE x RETURN r", "!22G03<22N27"),
            // Graphs.
            ("GRAPH g = g2 USE g MATCH (n) RETURN SUM(n.x)", "30"),
            ("GRAPH g = /public/g2 GRAPH h = g USE h MATCH (n) RETURN SUM(n.x)", "30"),
            ("PROPERTY GRAPH g :: ANY GRAPH = CURRENT_GRAPH USE g MATCH (n) RETURN SUM(n.x)", "6"),
            ("GRAPH lpg = g2 USE lpg MATCH (n) RETURN SUM(n.x)", "30"),
            ("GRAPH g = VALUE { RETURN GRAPH g2 AS q } USE g MATCH (n) RETURN SUM(n.x)", "30"),
            ("GRAPH g = g2 USE g MATCH (n) RETURN SUM(n.x) AS a NEXT MATCH (n) RETURN a, SUM(n.x) AS b NEXT USE g MATCH (n) RETURN a, b, COUNT(*)", "30, 6, 2"),
            // `USE` ends with its statement, also in a nested body.
            ("USE g2 MATCH (n) RETURN SUM(n.x) AS a NEXT MATCH (n) RETURN SUM(n.x)", "6"),
            ("USE g2 MATCH (n) RETURN SUM(n.x) AS a NEXT MATCH (n) RETURN VALUE { MATCH (m) RETURN SUM(m.x) AS s } LIMIT 1", "6"),
            ("SELECT SUM(n.x) AS a FROM g2 MATCH (n) NEXT MATCH (n) RETURN SUM(n.x)", "6"),
            ("USE g2 { MATCH (n) RETURN SUM(n.x) AS a NEXT MATCH (n) RETURN SUM(n.x) AS b } NEXT MATCH (n) RETURN b, SUM(n.x)", "30, 6"),
            ("USE g2 INSERT (:Q {x: 1}) NEXT INSERT (:Q {x: 2}) NEXT MATCH (n:Q) RETURN SUM(n.x)", "2"),
            ("GRAPH g = none USE g MATCH (n) RETURN n", "!42002"),
            ("GRAPH g = 1 USE g MATCH (n) RETURN n", "!42001"),
            ("VALUE g = GRAPH g2 USE g MATCH (n) RETURN SUM(n.x)", "30"),
            // Declared types.
            ("VALUE x :: STRING(3) = 'abc ' RETURN x", "'abc'"),
            ("VALUE x INT = 1 RETURN x", "1"),
            ("VALUE x TYPED INT | STRING = TRUE RETURN x", "!22G03"),
            ("VALUE x INT NOT NULL = NULL RETURN x", "!22004"),
            // An error of a definition that no one reads.
            ("VALUE x = 1 / 0 RETURN 1", "!22012<22N28"),
            ("VALUE x = 1 / 0 MATCH (n:Z) RETURN n", "!22012<22N28"),
        ]).await;
    }
}

lpg_test! {
    /// A definition is evaluated once for each run of its body, however often
    /// it is read.
    async fn a_definition_is_evaluated_once(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1}), (:P {x: 2}), (:P {x: 3})").await;
        let tick = Arc::new(Tick::default());
        let params = vec![crate::proc::Parameter::new("x")];
        db.register_function("test.tick", params, "y", tick.clone()).unwrap();
        let once = "VALUE { CALL test.tick(1) YIELD y RETURN y }";
        for (q, want, calls) in [
            (format!("VALUE v = {once} MATCH (p:P) RETURN SUM(p.x + v + v) AS s"), "12", 1),
            (format!("VALUE v = {once} MATCH (p:P) RETURN p.x AS x NEXT RETURN SUM(x + v) AS s NEXT RETURN s, v"), "9, 1", 1),
            (format!("VALUE v = {once} MATCH (p:P) CALL (p) {{ RETURN p.x + v AS y }} RETURN SUM(y) AS s"), "9", 1),
            (format!("MATCH (p:P) CALL (p) {{ VALUE v = {once} FOR i IN [1, 2] RETURN SUM(v * i) AS y }} RETURN SUM(y) AS s"), "9", 3),
            (format!("VALUE v = {once} MATCH (p:Z) RETURN COUNT(*) AS c"), "0", 1),
            // A page of no rows, which reads none of its input (rmp #626).
            (format!("VALUE v = {once} RETURN 1 AS x LIMIT 0 NEXT RETURN COUNT(*) + v AS s NEXT RETURN s, v"), "1, 1", 1),
            (format!("VALUE v = {once} LIMIT 0 RETURN 1 AS x NEXT LIMIT 0 RETURN COUNT(*) + v AS s"), "1", 1),
            (format!("MATCH (p:P) CALL (p) {{ VALUE v = {once} LIMIT 0 RETURN COUNT(*) + v AS y }} RETURN SUM(y) AS s"), "3", 3),
            ("TABLE t = { CALL test.tick(1) YIELD y RETURN y } FOR r IN t FOR q IN t RETURN COUNT(*) AS c".into(), "1", 1),
            (format!("MATCH (p:P) RETURN p.x AS x NEXT {{ VALUE v = {once} RETURN SUM(x + v) AS s }}"), "9", 1),
        ] {
            tick.0.store(0, Ordering::SeqCst);
            assert_eq!(outcome(&s, &q, &Parameters::new()).await, want, "{q}");
            assert_eq!(tick.0.load(Ordering::SeqCst), calls, "{q}");
        }
    }
}

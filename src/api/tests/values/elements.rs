//! Graph patterns that declare a variable whose value is a node or an edge:
//! rmp #605.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

/// The only value of the only row of `q`.
async fn one(s: &Session, q: &str) -> Value {
    rows(s, q).await[0][0].clone()
}

lpg_test! {
    /// A pattern joins with the variable by identity, whatever gave it its
    /// value; NULL and an element of another graph match nothing, and another
    /// value fails.
    async fn a_pattern_joins_with_a_value(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:P {x: 1})-[:K {w: 1}]->(:P {x: 2})-[:K {w: 2}]->(:P {x: 3})").await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        rows(&s, "USE g2 INSERT (:P {x: 10})-[:K {w: 10}]->(:P {x: 20})").await;
        let mut p = param("n", one(&s, "MATCH (n:P {x: 1}) RETURN n").await);
        p.insert("e".into(), one(&s, "MATCH ()-[e:K {w: 1}]->() RETURN e").await);
        p.insert("h".into(), one(&s, "USE g2 MATCH (n:P {x: 10}) RETURN n").await);
        p.insert("i".into(), one(&s, "USE g2 MATCH ()-[e]->() RETURN e").await);
        p.insert("m".into(), one(&s, "MATCH (n:P {x: 2}) RETURN n").await);
        p.insert("one".into(), Value::Int(1));
        p.insert("none".into(), Value::Null);
        p.insert("empty".into(), Value::List(Vec::new().into()));
        let nodes = "MATCH (n:P) RETURN COLLECT_LIST(n) AS ns NEXT FOR x IN ns";
        let edges = "MATCH ()-[e:K]->() RETURN COLLECT_LIST(e) AS es NEXT FOR f IN es";
        let two = format!("{nodes} FOR y IN ns");
        for (head, cases) in [
            (nodes, &[
                ("MATCH (x) RETURN COUNT(*)", "3"),
                ("MATCH (x)-[:K]->(y) RETURN x.x, y.x ORDER BY x.x", "1, 2; 2, 3"),
                ("MATCH (y)-[:K]->(x) RETURN y.x, x.x ORDER BY x.x", "1, 2; 2, 3"),
                ("MATCH (x:P {x: 2})-[:K]->(y) RETURN y.x", "3"),
                ("MATCH (x:Q) RETURN COUNT(*)", "0"),
                ("MATCH (x WHERE x.x > 1)-[:K]->(y) RETURN y.x", "3"),
                ("MATCH (x)-[:K]->(y) WHERE x.x = 1 RETURN y.x", "2"),
                ("MATCH (x)-[:K]->{1,2}(y) RETURN x.x, y.x ORDER BY x.x, y.x", "1, 2; 1, 3; 2, 3"),
                ("MATCH ANY SHORTEST (x)-[:K]->+(y) RETURN x.x, y.x ORDER BY x.x, y.x", "1, 2; 1, 3; 2, 3"),
                ("MATCH (x)-[:K]->(y), (y)-[:K]->(z) RETURN x.x, z.x", "1, 3"),
                ("MATCH (x)-[:K]->(y) MATCH (z)-[:K]->(x) RETURN z.x, y.x", "1, 3"),
                ("OPTIONAL MATCH (x)-[:K]->(y) RETURN x.x, y.x ORDER BY x.x", "1, 2; 2, 3; 3, NULL"),
                ("FILTER EXISTS { (x)-[:K]->() } RETURN x.x ORDER BY x.x", "1; 2"),
                ("RETURN x.x, VALUE { MATCH (x)-[:K]->(y) RETURN y.x } AS y ORDER BY x.x", "1, 2; 2, 3; 3, NULL"),
                ("CALL (x) { MATCH (x)-[:K]->(y) RETURN y } RETURN x.x, y.x ORDER BY x.x", "1, 2; 2, 3"),
                ("RETURN x UNION MATCH (x:P) RETURN x NEXT MATCH (x)-[:K]->(y) RETURN y.x ORDER BY y.x", "2; 3"),
                ("MATCH (x)-[:K]->(y) RETURN * NEXT RETURN x.x, y.x ORDER BY x.x", "1, 2; 2, 3"),
                // An implicit join with a group variable.
                ("MATCH ((x)-[:K]->(y)){1,2} RETURN y", "!42000"),
            ][..]),
            (&two, &[
                ("MATCH (x)-[e:K]->(y) RETURN e.w ORDER BY e.w", "1; 2"),
                ("MATCH (x)-[:K]->{2}(y) RETURN x.x, y.x", "1, 3"),
            ]),
            (edges, &[
                ("MATCH (a)-[f]->(b) RETURN a.x, f.w, b.x ORDER BY a.x", "1, 1, 2; 2, 2, 3"),
                ("MATCH (a)-[f:K]->(b {x: 3}) RETURN a.x", "2"),
                ("MATCH ()-[f:Z]->() RETURN COUNT(*)", "0"),
                ("MATCH (a)<-[f]-(b) RETURN a.x, b.x ORDER BY a.x", "2, 1; 3, 2"),
                // DIFFERENT EDGES holds for them too.
                ("FOR g IN es MATCH ()-[f]->(), ()-[g]->() RETURN COUNT(*)", "2"),
            ]),
            ("", &[
                ("LET m = $n MATCH (m)-[:K]->(y) RETURN y.x", "2"),
                ("FOR m IN [$n, NULL, $n] MATCH (m)-[:K]->(y) RETURN y.x", "2; 2"),
                ("FOR m IN [$n, NULL] OPTIONAL MATCH (m)-[:K]->(y) RETURN m IS NULL, y.x", "FALSE, 2; TRUE, NULL"),
                ("LET m = $none MATCH (m) RETURN m", ""),
                ("LET f = $none MATCH ()-[f]->() RETURN f", ""),
                ("FOR r IN [{n: $n}] LET m = r.n MATCH (m)-[:K]->(y) RETURN y.x", "2"),
                ("LET f = $e MATCH (a)-[f]->(b) RETURN a.x, b.x", "1, 2"),
                ("MATCH (n:P {x: 1}) LET m = VALUE { RETURN n AS q } MATCH (m)-[:K]->(y) RETURN y.x", "2"),
                ("MATCH (n:P) LET m = CASE WHEN n.x = 1 THEN n ELSE NULL END MATCH (m)-[:K]->(y) RETURN y.x", "2"),
                ("MATCH (n:P {x: 1}) CALL (n) { RETURN [n] AS l NEXT FOR q IN l RETURN q } MATCH (q)-[:K]->(y) RETURN y.x", "2"),
                // A path search shares only its end nodes (rmp #614).
                ("LET m = $m MATCH ANY (a)-[]->(m)-[]->(b) RETURN b.x", "!42000"),
                ("FOR m IN [$m] MATCH ANY SHORTEST (a)-[]->{0,1}(m)-[]->(b) RETURN b.x", "!42000"),
                ("LET f = $e MATCH ANY (a)-[f]->(b) RETURN b.x", "!42000"),
                ("LET m = $m MATCH ANY (a)-[]->(x)-[]->(b) WHERE x = m RETURN a.x, b.x", "1, 3"),
                ("LET m = $n MATCH ANY SHORTEST (m)-[]->{2}(b) RETURN m.x, b.x", "1, 3"),
                // A value that is no element: known before the statement runs,
                // or not.
                ("LET m = 1 MATCH (m) RETURN m", "!42000<22N27"),
                ("FOR m IN [1, 2] MATCH (m) RETURN m", "!42000<22N27"),
                ("FOR x IN $empty WITH ORDINALITY m MATCH (m) RETURN m", "!42000<22N27"),
                ("MATCH p = (a)-[:K]->(b) MATCH (p) RETURN p", "!42000<22N27"),
                ("MATCH p = (a)-[:K]->(b) RETURN p NEXT MATCH (p) RETURN p", "!42000<22N27"),
                ("LET m = $one MATCH (m) RETURN m", "!22G03<22N27"),
                ("LET m = $one OPTIONAL MATCH (m) RETURN m", "!22G03<22N27"),
                ("LET m = $e MATCH (m) RETURN m", "!22G03<22N27"),
                ("LET f = $n MATCH ()-[f]->() RETURN f", "!22G03<22N27"),
                ("FOR m IN $empty MATCH (m) RETURN m", ""),
                // An element of another graph.
                ("LET m = $h MATCH (m) RETURN m.x", ""),
                ("LET m = $h MATCH (m)-[:K]->(y) RETURN y.x", ""),
                ("LET f = $i MATCH ()-[f]->(y) RETURN y.x", ""),
                ("LET m = $h OPTIONAL MATCH (m)-[:K]->(y) RETURN m IS NULL, y.x", "FALSE, NULL"),
                ("LET m = $h RETURN m NEXT USE g2 MATCH (m)-[:K]->(y) RETURN y.x", "20"),
                ("LET m = $n RETURN m NEXT USE g2 MATCH (m) RETURN m", ""),
                ("USE g2 MATCH (n) RETURN n NEXT MATCH (n) RETURN COUNT(*)", "0"),
                ("USE g2 MATCH (n) RETURN n NEXT USE g2 MATCH (n) RETURN COUNT(*)", "2"),
                ("MATCH (n) RETURN n UNION ALL USE g2 MATCH (n) RETURN n NEXT MATCH (n) RETURN COUNT(*)", "3"),
                // One that the transaction deleted.
                ("MATCH (n:P {x: 1}) DETACH DELETE n ;; LET m = $n MATCH (m) RETURN m", "!22G11"),
            ]),
        ] {
            let texts: Vec<String> = cases.iter().map(|(q, _)| format!("{head} {q}")).collect();
            let cases: Vec<(&str, &str)> =
                texts.iter().zip(cases).map(|(q, (_, want))| (&**q, *want)).collect();
            check_with(&s, &p, &cases).await;
        }
    }
}

//! What the writing statements store after each form of query that sprint 14
//! added.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

lpg_test! {
    /// A write changes elements of the graph in use only. One of an element
    /// of another graph fails: it may not be left out without an error.
    async fn a_write_of_an_element_of_another_graph_fails(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH g2 ANY").await;
        rows(&s, "INSERT (:P {i: 1})-[:K {i: 2}]->(:P {i: 3})").await;
        rows(&s, "USE g2 INSERT (:P {i: 10})-[:K {i: 20}]->(:P {i: 30})").await;
        let node = "USE g2 MATCH (n) RETURN n NEXT ";
        let edge = "USE g2 MATCH ()-[n]->() RETURN n NEXT ";
        let both = "MATCH (n) RETURN n UNION ALL USE g2 MATCH (n) RETURN n NEXT ";
        let list = "USE g2 MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns ";
        let path = "USE g2 MATCH n = ()-[]->() RETURN n NEXT ";
        let mut wrong = Vec::new();
        for (from, write) in [
            (node, "SET n.i = 0"), (node, "SET n = {}"), (node, "SET n:L"), (node, "REMOVE n.i"),
            (node, "REMOVE n:P"), (node, "DETACH DELETE n"), (node, "DELETE n"),
            (edge, "SET n.i = 0"), (edge, "SET n = {}"), (edge, "REMOVE n.i"), (edge, "DELETE n"),
            (both, "SET n.i = 0"), (both, "SET n = {}"), (both, "SET n:L"), (both, "REMOVE n.i"),
            (both, "REMOVE n:P"), (both, "DETACH DELETE n"),
            (both, "USE g2 SET n.i = 0"), (both, "USE g2 DETACH DELETE n"),
            (list, "DETACH DELETE n"), (path, "DETACH DELETE n"),
            (both, "INSERT (n)-[:Z]->(:Z)"),
        ] {
            let text = format!("{from}{write}");
            let got = outcome(&s, &text, &Parameters::new()).await;
            let want = if write.starts_with("INSERT") { "!G1003" } else { "!22G03<22N27" };
            if got != want {
                wrong.push(format!("{text}\n  got {got}"));
            }
        }
        check(&s, &[
            ("MATCH (x {i: 1}) RETURN x NEXT USE g2 MATCH (y {i: 10}) SET y.s = x.i ;; USE g2 MATCH (n) RETURN n.i, n.s ORDER BY n.i", "10, 1; 30, NULL"),
            ("MATCH (x {i: 1}) RETURN x NEXT USE g2 INSERT (:N {i: x.i}) ;; USE g2 MATCH (n:N) RETURN n.i", "1"),
            ("MATCH (x {i: 1}) SET x.s = 1 RETURN x NEXT USE g2 MATCH (y {i: 10}) SET y.s = x.s ;; USE g2 MATCH (n) WHERE n.s = 1 RETURN n.i", "10"),
            ("USE g2 MATCH (n) DETACH DELETE n ;; MATCH (n) RETURN COUNT(*)", "2"),
            ("USE g2 MATCH (n) RETURN n NEXT USE g2 SET n.s = 1 ;; USE g2 MATCH (n) RETURN SUM(n.s)", "2"),
            ("MATCH (n) RETURN n NEXT CALL (n) { USE g2 INSERT (:N {i: n.i}) } ;; USE g2 MATCH (n:N) RETURN n.i ORDER BY n.i", "1; 3"),
        ]).await;
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

//! What the writing statements store after each form of query that sprint 14
//! added: in open and closed graphs, in several graphs, under declared types,
//! indexes and constraints.

use std::fmt::Write as _;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{
    ConstraintKind, Entity, ExportScope, Format, ImportMode, ImportRequest, ImportTarget,
    IndexKind, OnInvalid,
};

lpg_test! {
    /// Every writing statement after each form that gives it its rows. The
    /// nodes 1, 2 (`:P`) and 3 (`:Q`) are joined by five edges, of weights 1
    /// to 5: two paths `:K`, an undirected edge `:U`, and a loop of each kind.
    async fn a_write_after_each_form(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (a:P {i: 1, k: 1})-[:K {w: 1}]->(b:P {i: 2, k: 2})-[:K {w: 2}]->(:Q {i: 3}), \
                  (a)~[:U {w: 3}]~(b), (a)-[:L {w: 4}]->(a), (b)~[:U {w: 5}]~(b)").await;
        const K: &str = " ;; MATCH (n) RETURN n.i, n.k ORDER BY n.i";
        const S: &str = " ;; MATCH (n) WHERE n.s IS NOT NULL RETURN n.i, n.s ORDER BY n.i";
        const N: &str = " ;; MATCH (n) RETURN n.i ORDER BY n.i";
        const E: &str = " ;; MATCH ()-[e]->() RETURN e.w AS w UNION MATCH ()~[e]~() RETURN e.w AS w \
                          NEXT RETURN w ORDER BY w";
        let ns = "MATCH (n:P) RETURN COLLECT_LIST(n) AS ns NEXT ";
        let mut wrong = Vec::new();
        for (text, read, want) in [
            // Path unions.
            ("MATCH (x:P) | (x:Q) SET x.s = 1", S, "1, 1; 2, 1; 3, 1"),
            ("MATCH (x:P) |+| (x) SET x.k = COALESCE(x.k, 0) + 1", K, "1, 2; 2, 3; 3, 1"),
            ("MATCH (x:P {i: 1})-[:K]->(y) | (x:Q) SET y.s = 1", S, "2, 1"),
            ("MATCH (x:P {i: 1})-[:K]->(y) | (x:Q) DELETE y", N, "!G1001"),
            ("MATCH (x:P {i: 1})-[:K]->(y) | (x:Q) DETACH DELETE y", N, "1; 3"),
            ("MATCH (x:P {i: 1})-[:K]->(y) | (x:Q) DETACH DELETE y", E, "4"),
            ("MATCH (x:P {i: 1})-[:K]->(y) | (x:Q) REMOVE y.k", K, "1, 1; 2, NULL; 3, NULL"),
            ("MATCH (x:P {i: 1})-[:K]->(y) | (x:Q) INSERT (x)-[:Z]->(y)", N, "!22004"),
            ("MATCH (x:P) |+| (x:P) INSERT (x)-[:Z {w: x.i + 10}]->(:N {i: x.i + 10})", N, "1; 2; 3; 11; 11; 12; 12"),
            // OPTIONAL { }.
            ("MATCH (a:P) OPTIONAL { MATCH (a)-[:K]->(b:Q) } SET b.s = a.i", S, "3, 2"),
            ("MATCH (a:P) OPTIONAL { MATCH (a)-[e:L]->(b) MATCH (b)-[f:K]->(c) } DELETE e, f", E, "2; 3; 5"),
            ("MATCH (a:P) OPTIONAL { MATCH (a)-[:K]->(b:Q) } DETACH DELETE b", N, "1; 2"),
            // CALL, once for each row: a call sees what the ones before wrote.
            ("MATCH (a:P) CALL (a) { INSERT (a)-[:Z {w: a.i + 20}]->(:N {i: a.i + 10}) }", N, "1; 2; 3; 11; 12"),
            ("MATCH (a:P) CALL (a) { INSERT (a)-[:Z {w: a.i + 20}]->(:N {i: a.i + 10}) }", E, "1; 2; 3; 4; 5; 21; 22"),
            ("FOR i IN [1, 2, 3] MATCH (a:P {i: 1}) CALL (a) { SET a.k = a.k + 1 }", K, "1, 4; 2, 2; 3, NULL"),
            ("FOR x IN [1, 2, 3] CALL (x) { MATCH (a:P {k: x}) SET a.k = x + 1 }", K, "1, 4; 2, 4; 3, NULL"),
            ("MATCH (a:P), (b:P) CALL (a) { DETACH DELETE a }", N, "3"),
            ("MATCH (a:P) CALL (a) { DETACH DELETE a }", E, ""),
            ("MATCH (a:P) CALL (a) { MATCH (a)-[e:K]->(b) SET b.k = 9 REMOVE a:P }", " ;; MATCH (n:P) RETURN COUNT(*)", "0"),
            // Values that join.
            ("FOR x IN ns MATCH (x)-[:K]->(y) SET y.s = x.i", S, "2, 1; 3, 2"),
            ("FOR x IN ns MATCH (x)-[e:K]->(y) DELETE e", E, "3; 4; 5"),
            ("FOR x IN ns DETACH DELETE x", N, "3"),
            ("FOR x IN ns MATCH (y) FILTER SAME(x, y) REMOVE y:P", " ;; MATCH (n:P) RETURN COUNT(*)", "0"),
            // Undirected edges and loops.
            ("MATCH (a)~[e]~(b) DELETE e", E, "1; 2; 4"),
            ("MATCH (a)~[e:U {w: 3}]~(b) SET e.w = e.w + 10", E, "1; 2; 4; 5; 13"),
            ("MATCH (a)-[e]-(a) SET e.w = e.w * 10", E, "1; 2; 3; 40; 50"),
            ("MATCH (a)-[e]-(a) DELETE e", E, "1; 2; 3"),
            ("MATCH (b {i: 2}) DETACH DELETE b", E, "4"),
            ("MATCH (a {i: 1}) DETACH DELETE a", E, "2; 5"),
            ("INSERT (z:Z {i: 9})-[:L {w: 9}]->(z) ;; MATCH (z:Z) DELETE z", N, "!G1001"),
            ("INSERT (z:Z {i: 9})~[:L {w: 9}]~(z) ;; MATCH (z:Z)~[e]~(z) DELETE z, e", N, "1; 2; 3"),
            ("INSERT (z:Z {i: 9})~[:L {w: 9}]~(z) ;; MATCH (z:Z) DETACH DELETE z", E, "1; 2; 3; 4; 5"),
            ("MATCH (a {i: 1}), (b {i: 3}) INSERT (b)~[:U {w: 6}]~(a), (a)<-[:K {w: 7}]-(b) ;; MATCH (a {i: 1})<-[e:K]-(b) SET e.w = 8", E, "1; 2; 3; 4; 5; 6; 8"),
            // One element in several rows, and by two names in one row.
            ("MATCH (a:P), (b) SET a.k = a.k + 1", K, "1, 2; 2, 3; 3, NULL"),
            ("MATCH (a:P), (b) SET a.k = NULL", K, "1, NULL; 2, NULL; 3, NULL"),
            ("MATCH (a:P), (b:P) SET a.k = 5, b.k = 6", K, "!22G0M"),
            ("MATCH (a:P), (b:P) SET a = {i: a.i}, b:New", K, "1, NULL; 2, NULL; 3, NULL"),
            ("MATCH (a:P), (b:P) REMOVE a.k, b:P", " ;; MATCH (n:P) RETURN COUNT(*)", "0"),
            ("MATCH (a:P), (b) DETACH DELETE a, b", N, ""),
            ("MATCH (a:P {i: 1}) SET a = {i: 1, s: 2}, a:New ;; MATCH (n:New) SET n.k = n.s + 1", K, "1, 3; 2, 2; 3, NULL"),
            // Paths and group variables.
            ("MATCH p = (a {i: 1})-[:K]->{1,2}(b) DETACH DELETE p", N, ""),
            ("MATCH p = (a {i: 1})-[:K]->{1,2}(b) DELETE p", N, "!G1001"),
            ("MATCH (a {i: 1})-[e:K]->{2}(b) FOR x IN e DELETE x", E, "3; 4; 5"),
            // An element changed or deleted earlier.
            ("MATCH (a {i: 1})-[e:K]->(b) DELETE e INSERT (a)-[:K {w: 9}]->(b)", E, "2; 3; 4; 5; 9"),
            ("MATCH (a {i: 1})-[e:K]->(b) DELETE e SET e.w = 7", E, "!22G11"),
            ("MATCH (a {i: 1})-[e:K]->(b) DELETE e ;; MATCH (a {i: 1})-[e:K]->(b) SET e.w = 7", E, "2; 3; 4; 5"),
            ("MATCH (a:P) LET j = a.i DETACH DELETE a INSERT (:P {i: j + 10, k: j})", " ;; MATCH (n:P) RETURN n.i, n.k ORDER BY n.i", "11, 1; 12, 2"),
            ("MATCH (a:P {i: 1}) SET a.k = 7 SET a.k = a.k + 1", K, "1, 8; 2, 2; 3, NULL"),
            ("MATCH (a:P {i: 1}) SET a.k = 7 MATCH (b:P {k: 7}) SET b.k = 8", K, "1, 8; 2, 2; 3, NULL"),
            ("MATCH (a:P) SET a:R REMOVE a:P INSERT (:P {i: a.i + 10})", " ;; MATCH (n:P) RETURN n.i ORDER BY n.i", "11; 12"),
            // A read after a write in one program.
            ("MATCH (a:P) INSERT (:P {i: a.i + 10}) RETURN COUNT(*) AS c NEXT MATCH (n:P) SET n.s = c", S, "1, 2; 2, 2; 11, 2; 12, 2"),
            ("MATCH (a:P {i: 1})-[e:K]->() DELETE e RETURN a NEXT SET a.k = CASE WHEN EXISTS { MATCH (a)-[:K]->() } THEN 1 ELSE 0 END", K, "1, 0; 2, 2; 3, NULL"),
            ("MATCH (a:P {i: 1}) DETACH DELETE a RETURN 1 AS one NEXT MATCH (n) SET n.s = one", S, "2, 1; 3, 1"),
            ("MATCH (n:Q) RETURN n AS m NEXT SET m.s = 1 REMOVE m:Q", " ;; MATCH (n:Q) RETURN COUNT(*)", "0"),
            // The operand of a set operator gives the element.
            ("MATCH (n:P) RETURN n UNION MATCH (n) RETURN n NEXT SET n.s = n.i", S, "1, 1; 2, 2; 3, 3"),
            ("MATCH (n) RETURN n EXCEPT MATCH (n:P) RETURN n NEXT DETACH DELETE n", N, "1; 2"),
            ("MATCH (n) RETURN n EXCEPT MATCH (n:P) RETURN n NEXT DETACH DELETE n", E, "1; 3; 4; 5"),
        ] {
            let text = if text.contains(" ns ") { format!("{ns}{text}") } else { text.to_string() };
            let got = outcome(&s, &format!("{text}{read}"), &Parameters::new()).await;
            if got != want {
                wrong.push(format!("{text}{read}\n  got  {got}\n  want {want}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // Nothing of it stays.
        assert_eq!(outcome(&s, &K[4..], &Parameters::new()).await, "1, 1; 2, 2; 3, NULL");
        assert!(db.check_integrity().await.unwrap().is_ok());
    }
}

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

lpg_test! {
    /// Every change that leaves a closed graph with an element of no type
    /// fails and stores nothing.
    async fn no_change_breaks_a_closed_graph(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE GRAPH c { (:A {k INT NOT NULL, s STRING(3)}), (:A&B {k INT NOT NULL, b INT}), \
                  (:D {k INT}), NODE TYPE X (:X => :Y {k INT}), \
                  (:A)-[:E {w INT}]->(:D), (:A&B)-[:E {w INT NOT NULL}]->(:D), (:D)~[:U {w INT}]~(:D), \
                  (X)-[:F]->(X), (:D)~[:M {c CHAR(2)}]~(:D), (:A)~[:M {c CHAR(4)}]~(:D) }").await;
        rows(&s, "USE c INSERT (:A {k: 1, s: 'a'})-[:E]->(d:D {k: 2}), (d)~[:U {w: 1}]~(d), \
                  (x:X&Y {k: 3})-[:F]->(x), (:A {k: 4})").await;
        let mut wrong = Vec::new();
        for (text, want) in [
            ("MATCH (a:A) SET a = {s: 'b'}", "!G2000"),
            ("MATCH (a:A) SET a = {}", "!G2000"),
            ("MATCH (a:A {k: 1}) SET a = {k: 5} ;; USE c MATCH (a:A) RETURN a.k, a.s ORDER BY a.k", "4, NULL; 5, NULL"),
            ("MATCH (a:A) REMOVE a.k", "!G2000"),
            ("MATCH (a:A) SET a.k = NULL", "!G2000"),
            ("MATCH (a:A) SET a.z = 1", "!G2000"),
            ("MATCH (a:A) SET a.k = 'x'", "!G2000"),
            ("MATCH (a:A) REMOVE a:A", "!G2000"),
            ("MATCH (a:A) SET a:D", "!G2000"),
            ("MATCH (a:A) SET a:New", "!G2000"),
            // The labels fit another type, but not the properties.
            ("MATCH (a:A {k: 1}) SET a:B", "!G2000"),
            // They fit, but the edge at the node needs its property.
            ("MATCH (a:A {k: 1}) SET a:B, a.s = NULL", "!G2000"),
            ("MATCH (a:A {k: 1})-[e]->() SET a:B, a.s = NULL, e.w = 1 ;; USE c MATCH (a:A&B)-[e]->() RETURN e.w", "1"),
            ("MATCH (a:A {k: 1})-[e]->() SET a:B, a.s = NULL, e.w = 1 REMOVE e.w", "!G2000"),
            ("MATCH (a:A {k: 1})-[e]->() DELETE e SET a:B, a.s = NULL ;; USE c MATCH (a:A&B) RETURN a.k", "1"),
            ("MATCH (a:A {k: 4}) SET a:B, a.b = 1 ;; USE c MATCH (a:A&B) RETURN a.k, a.b", "4, 1"),
            ("MATCH (a:A {k: 4}) SET a:B, a.b = 1 REMOVE a:B", "!G2000"),
            ("MATCH (a:A {k: 4}) SET a:B, a.b = 1 REMOVE a:B, a.b ;; USE c MATCH (a:B) RETURN COUNT(*)", "0"),
            // The statement ends in a valid state, each of its parts too.
            ("MATCH (a:A) REMOVE a.k SET a.k = 1", "!G2000"),
            // A key label and an implied one.
            ("MATCH (x:X) REMOVE x:X", "!G2000"),
            ("MATCH (x:X) REMOVE x:Y ;; USE c MATCH (x:X) SET x:Y ;; USE c MATCH (x:X&Y)-[:F]->(x) RETURN x.k", "3"),
            ("MATCH (x:X) REMOVE x:X, x:Y", "!G2000"),
            // Edges, their direction and their ends.
            ("MATCH (d:D) INSERT (d)-[:U]->(d)", "!G2000"),
            ("MATCH (d:D) INSERT (d)~[:U]~(d) ;; USE c MATCH (d:D)~[e:U]~(d) RETURN COUNT(DISTINCT e)", "2"),
            ("MATCH (d:D), (a:A {k: 1}) INSERT (d)~[:U]~(a)", "!G2000"),
            ("MATCH (d:D), (a:A {k: 1}) INSERT (d)-[:E]->(a)", "!G2000"),
            ("MATCH (d:D), (a:A {k: 1}) INSERT (d)~[:M {c: 'x'}]~(a), (d)~[:M {c: 'x'}]~(d) ;; \
              USE c MATCH (d:D)~[e:M]~(n) RETURN DISTINCT CHAR_LENGTH(e.c) AS l ORDER BY l", "2; 4"),
            ("MATCH ()~[e:U]~() SET e.w = 'x'", "!G2000"),
            ("MATCH ()~[e:U]~() SET e = {z: 1}", "!G2000"),
            // In several rows, by CALL, and after a delete.
            ("MATCH (a:A) CALL (a) { SET a.k = NULL }", "!G2000"),
            ("MATCH (a:A) |+| (a:A) REMOVE a.k", "!G2000"),
            ("MATCH (a:A) OPTIONAL { MATCH (a)-[:E]->(d) } REMOVE d:D", "!G2000"),
            ("MATCH (a:A) RETURN COLLECT_LIST(a) AS ns NEXT USE c FOR x IN ns MATCH (x)-[e]->(y) SET y:New", "!G2000"),
            ("MATCH (d:D) DETACH DELETE d INSERT (:D {k: 'x'})", "!G2000"),
            ("MATCH (d:D) DETACH DELETE d INSERT (:D {k: 9}) ;; USE c MATCH (d:D) RETURN d.k", "9"),
        ] {
            let got = outcome(&s, &format!("USE c {text}"), &Parameters::new()).await;
            if got != want {
                wrong.push(format!("{text}\n  got  {got}\n  want {want}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // An error ends the transaction, so that no write before it stays.
        for text in ["USE c MATCH (a:A) SET a.k = NULL", "USE c MATCH (a:A) SET a:New"] {
            let tx = s.begin(TransactionOptions::default()).await.unwrap();
            for (t, ok) in [("USE c INSERT (:D {k: 77})", true), (text, false), ("USE c INSERT (:D {k: 78})", false)] {
                let r = match tx.execute(t, Parameters::new()).await {
                    Ok(mut st) => st.next().await.map(|_| ()),
                    Err(e) => Err(e),
                };
                assert_eq!(r.is_ok(), ok, "{t}: {r:?}");
            }
            assert!(tx.commit().await.is_err());
        }
        assert_eq!(int(&s, "USE c MATCH (n) RETURN COUNT(*) AS c").await, 4);
    }
}

/// Property types and values, each paired with every other.
const TYPES: [&str; 22] = [
    "STRING(2, 4)",
    "CHAR(3)",
    "BYTES(2)",
    "BINARY(2)",
    "INT8",
    "INT16",
    "UINT8",
    "INT(3)",
    "DECIMAL(4, 2)",
    "FLOAT32",
    "FLOAT",
    "BOOL",
    "INT | STRING",
    "LIST<INT8>",
    "LIST<STRING(2) NOT NULL>",
    "LIST<DECIMAL(4, 2)>",
    "DATE",
    "DURATION",
    "ANY PROPERTY VALUE",
    "INT128",
    "FLOAT128",
    "CHAR(2) | DECIMAL(5, 1)",
];
const LITERALS: [&str; 30] = [
    "1",
    "200",
    "-1",
    "1000",
    "1.5M",
    "1.50M",
    "1.555M",
    "123.45M",
    "1e0",
    "1.5e0",
    "0.1e0",
    "16777217",
    "1e300",
    "'a'",
    "'ab'",
    "'abc '",
    "'abcde'",
    "'éé'",
    "X'01'",
    "X'010000'",
    "X'010203'",
    "TRUE",
    "[1, 2]",
    "[300]",
    "[]",
    "['a']",
    "['ab ']",
    "[1.5M]",
    "DATE '2024-01-01'",
    "DURATION 'P1D'",
];

lpg_test! {
    /// One value has one stored form, or one refusal, in a property of a
    /// declared type, whichever way it is written there.
    async fn every_way_to_store_a_value_gives_the_same(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let mut ty = String::new();
        for (i, t) in TYPES.iter().enumerate() {
            write!(ty, "{}p{i} {t}", if i == 0 { "" } else { ", " }).unwrap();
        }
        let ty = format!("{{(:T {{uid INT, {ty}}}), (:T)-[:E {{{ty}}}]->(:T)}}");
        rows(&s, &format!("CREATE GRAPH TYPE ty {ty}")).await;
        rows(&s, "CREATE GRAPH g TYPED ty").await;
        rows(&s, "CREATE GRAPH src ANY").await;
        rows(&s, "USE g INSERT (:T {uid: 0})-[:E]->(:T)").await;
        let read = "USE g MATCH (n:T {uid: 1}) RETURN n";
        let mut wrong = Vec::new();
        let mut stored: Vec<(usize, String)> = Vec::new();
        let mut uid = 0;
        for (i, t) in TYPES.iter().enumerate() {
            for v in LITERALS {
                uid += 1;
                rows(&s, &format!("USE src INSERT (:T {{uid: {uid}, p{i}: {v}}})")).await;
                let value = rows(&s, &format!("RETURN {v} AS v")).await.remove(0).remove(0);
                let p = param("v", value);
                let one = format!("{read}.p{i} AS v");
                let edge = format!("USE g MATCH ()-[e:E]->() RETURN e.p{i} AS v");
                let ways = [
                    format!("USE g INSERT (:T {{uid: 1, p{i}: {v}}}) ;; {one}"),
                    format!("USE g INSERT (:T {{uid: 1, p{i}: $v}}) ;; {one}"),
                    format!("USE g INSERT (n:T {{uid: 1}}) SET n.p{i} = {v} ;; {one}"),
                    format!("USE g INSERT (n:T {{uid: 1}}) ;; USE g MATCH (n {{uid: 1}}) SET n = {{uid: 1, p{i}: $v}} ;; {one}"),
                    format!("LET x = {v} RETURN x NEXT USE g INSERT (:T {{uid: 1, p{i}: x}}) ;; {one}"),
                    format!("USE src MATCH (o {{uid: {uid}}}) RETURN o NEXT USE g INSERT (:T {{uid: 1, p{i}: o.p{i}}}) ;; {one}"),
                    format!("FOR x IN [{v}] CALL (x) {{ USE g INSERT (:T {{uid: 1, p{i}: x}}) }} ;; {one}"),
                    format!("USE g MATCH (n {{uid: 0}}) INSERT (n)-[:E {{p{i}: {v}}}]->(n) ;; {edge} NEXT FILTER v IS NOT NULL RETURN v"),
                    format!("USE g MATCH ()-[e:E]->() SET e.p{i} = $v ;; {edge}"),
                ];
                let mut got = Vec::new();
                for w in &ways {
                    got.push(outcome(&s, w, &p).await);
                }
                if got.iter().any(|g| *g != got[0]) {
                    wrong.push(format!("{t} <- {v}: {got:?}"));
                }
                if !got[0].starts_with('!') {
                    stored.push((uid, got[0].clone()));
                }
            }
        }
        println!("{} of {uid} pairs are stored", stored.len());
        // The graph that has them all, by a copy, an import and a restore.
        let shown_of = async |s: &Session, graph: &str| {
            let mut out = Vec::new();
            for i in 0..TYPES.len() {
                let q = format!("USE {graph} MATCH (n:T) WHERE n.p{i} IS NOT NULL RETURN n.uid AS u, n.p{i} AS v");
                for r in rows(s, &q).await {
                    let Value::Int(u) = r[0] else { panic!("{r:?}") };
                    out.push((usize::try_from(u).unwrap(), lexical(&r[1])));
                }
            }
            out.sort();
            out
        };
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).unwrap();
        // Without the values that INSERT refuses, a copy is accepted.
        let gone: Vec<String> = (1..=uid).filter(|u| !stored.iter().any(|x| x.0 == *u)).map(|u| u.to_string()).collect();
        rows(&s, &format!("USE src FOR u IN [{}] MATCH (n {{uid: u}}) DETACH DELETE n", gone.join(", "))).await;
        match rows_with(&s, "CREATE GRAPH copied TYPED ty AS COPY OF src", Parameters::new()).await {
            Err(e) => wrong.push(format!("copy: {e}")),
            Ok(_) => {
                let got = shown_of(&s, "copied").await;
                for x in stored.iter().filter(|x| !got.contains(x)) {
                    wrong.push(format!("copy: lacks {x:?}, has {:?}", got.iter().find(|g| g.0 == x.0)));
                }
            }
        }
        // A dump holds the values of a graph as they are, and an import checks
        // them only: it is of the copy, which has them adjusted.
        for (from, format, name) in [("copied", Format::Dump, "dump"), ("src", Format::JsonLines, "jsonl")] {
            if let Err(e) = s.export(ExportScope::Graph(format!("/public/{from}")), format, &dir, &[name]).await {
                wrong.push(format!("export {name}: {e}"));
                continue;
            }
            for (mode, m) in [(ImportMode::FastLoad, "fast"), (ImportMode::Transactional, "tx")] {
                let graph = format!("/public/{name}_{m}");
                rows(&s, &format!("CREATE GRAPH {graph} TYPED ty")).await;
                let to = ImportTarget::Graph(graph.clone());
                let mut req = ImportRequest::new(format, to, &dir, name, format!("{name}_{m}").as_str());
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
                match s.import(req).await {
                    Err(e) => wrong.push(format!("import {name} {m}: {e}")),
                    Ok(_) => {
                        let got = shown_of(&s, &graph).await;
                        for x in stored.iter().filter(|x| !got.contains(x)) {
                            wrong.push(format!("import {name} {m}: lacks {x:?}, has {:?}", got.iter().find(|g| g.0 == x.0)));
                        }
                        for x in got.iter().filter(|x| !stored.contains(x)) {
                            wrong.push(format!("import {name} {m}: has {x:?}"));
                        }
                    }
                }
            }
        }
        // A value that would be accepted as it is takes the declared scale too.
        rows(&s, "CREATE GRAPH d1 ANY").await;
        rows(&s, "USE d1 INSERT (:A {d: 1})-[:E {d: 1}]->(:A)").await;
        rows(&s, "CREATE GRAPH d2 {(:A {d DECIMAL(4, 2)}), (:A)-[:E {d DECIMAL(4, 2)}]->(:A)} AS COPY OF d1").await;
        let got = shown(&rows(&s, "USE d2 MATCH (n)-[e]->() RETURN n.d, e.d").await);
        if got != "1.00, 1.00" {
            wrong.push(format!("d2: {got}"));
        }
        // The order of the element types in a graph type says nothing.
        rows(&s, "CREATE GRAPH c1 {(:A {s CHAR(2)}), (:B)}").await;
        rows(&s, "USE c1 INSERT (:A {s: 'a'})").await;
        let copy = "CREATE GRAPH c2 {(:B), (:A {s CHAR(2)})} AS COPY OF c1";
        if let Err(e) = rows_with(&s, copy, Parameters::new()).await {
            wrong.push(format!("{copy}: {e}"));
        } else {
            let got = shown(&rows(&s, "USE c2 MATCH (n) RETURN n.s").await);
            assert_eq!(got, "'a '");
        }
        assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong.join("\n"));
    }
}

/// A random writing statement. What it stores does not depend on the order of
/// its rows.
fn drawn_write(rng: &mut ChaCha8Rng, uid: &mut i64) -> String {
    const LABELS: [&str; 3] = ["P", "Q", "N"];
    const KEYS: [&str; 9] = ["0", "1", "2", "3", "1.5M", "2e0", "'a'", "'b'", "TRUE"];
    let label = |rng: &mut ChaCha8Rng| LABELS[rng.random_range(0..3)];
    let k = KEYS[rng.random_range(0..KEYS.len())];
    let k2 = KEYS[rng.random_range(0..KEYS.len())];
    let (l, l2, m) = (label(rng), label(rng), label(rng));
    let (w, i, j) = (
        rng.random_range(0..4),
        rng.random_range(1..=*uid),
        rng.random_range(1..=*uid),
    );
    let edge = ["-[:K {w: #}]->", "<-[:K {w: #}]-", "~[:K {w: #}]~"][rng.random_range(0..3)]
        .replace('#', &w.to_string());
    match rng.random_range(0..18) {
        0..3 => {
            *uid += 2;
            format!(
                "INSERT (:{l} {{i: {}, k: {k}, v: {}}}){edge}(:{l2}&{m} {{i: {uid}, k: {k2}}})",
                *uid - 1,
                rng.random_range(0..40)
            )
        }
        3 => format!("MATCH (a {{i: {i}}}), (b {{i: {j}}}) INSERT (a){edge}(b)"),
        4 => format!("MATCH (n:{l} {{k: {k}}}) SET n.k = {k2}"),
        5 => format!("MATCH (n:{l}) |+| (n:{l2}) SET n:{m}, n.k = MOD(n.i, 4)"),
        6 => format!("MATCH (n:{l} {{k: {k}}}) REMOVE n:{l}"),
        7 => format!("MATCH (n:{l} {{k: {k}}}) REMOVE n.k SET n:{m}"),
        8 => format!("MATCH (n {{i: {i}}}) DETACH DELETE n"),
        9 => format!("MATCH (a:{l} {{k: {k}}})-[e:K]-(b) SET e.w = {w}, b.v = NULL"),
        10 => format!(
            "MATCH (a:{l}) CALL (a) {{ OPTIONAL MATCH (a)-[e:K]-(b) RETURN COUNT(e) AS c }} SET a.k = c"
        ),
        11 => format!(
            "MATCH (a:{l} {{k: {k}}}) LET j = a.i DETACH DELETE a INSERT (:{l} {{i: j, k: {k2}}})"
        ),
        12 => format!("MATCH (a)-[e:K {{w: {w}}}]-(b) DELETE e"),
        13 => format!("FOR x IN [0, 1, 2] CALL (x) {{ MATCH (n:{l} {{k: x}}) SET n.k = x + 1 }}"),
        14 => format!("MATCH (n:{l} {{k: {k}}}) SET n = {{i: n.i, k: {k2}}}, n:{m}"),
        15 => format!("MATCH (n {{i: {i}}}) SET n.v = {}", rng.random_range(0..40)),
        16 => format!(
            "MATCH (a:{l}) OPTIONAL {{ MATCH (a)-[e:K {{w: {w}}}]->(b:{m}) }} SET b.k = {k}, b:{l2}"
        ),
        _ => format!(
            "MATCH (n:{l}) RETURN COLLECT_LIST(n) AS ns NEXT USE # FOR x IN ns MATCH (x)-[e:K]->(y:{m}) SET y.k = {k} REMOVE y:{l2}"
        ),
    }
}

/// What a graph answers to queries that an index can serve, and to the same
/// ones in a form that none can.
fn reads() -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for l in ["P", "Q", "N"] {
        for k in [
            "0", "1", "2", "3", "4", "1.5M", "2e0", "2M", "'a'", "'b'", "TRUE",
        ] {
            for op in ["=", "<", ">="] {
                out.push((
                    format!("MATCH (n:{l}) WHERE n.k {op} {k} RETURN n.i ORDER BY n.i"),
                    Some(format!("MATCH (n) FILTER n:{l} AND COALESCE(n.k, NULL) {op} {k} RETURN n.i ORDER BY n.i")),
                ));
            }
        }
        out.push((
            format!("MATCH (n:{l}) RETURN n.i, n.k, n.v ORDER BY n.i"),
            None,
        ));
        out.push((
            format!("MATCH (n:{l}) RETURN n.i, n.k ORDER BY n.k, n.i"),
            Some(format!(
                "MATCH (n) FILTER n:{l} RETURN n.i, n.k ORDER BY COALESCE(n.k, NULL), n.i"
            )),
        ));
        out.push((
            format!("MATCH (n:{l}) WHERE n.k = 1 AND n.i > 3 RETURN n.i ORDER BY n.i"),
            Some(format!("MATCH (n) FILTER n:{l} AND COALESCE(n.k, NULL) = 1 AND COALESCE(n.i, 0) > 3 RETURN n.i ORDER BY n.i")),
        ));
    }
    for v in 0..40 {
        out.push((
            format!("MATCH (n:Q {{v: {v}}}) RETURN n.i"),
            Some(format!(
                "MATCH (n) FILTER n:Q AND COALESCE(n.v, NULL) = {v} RETURN n.i"
            )),
        ));
    }
    for w in 0..4 {
        out.push((
            format!("MATCH (a)-[e:K {{w: {w}}}]-(b) RETURN a.i, b.i ORDER BY a.i, b.i"),
            Some(format!("MATCH (a)-[e]-(b) FILTER COALESCE(e.w, NULL) = {w} RETURN a.i, b.i ORDER BY a.i, b.i")),
        ));
    }
    out.push((
        "MATCH (a)-[e]->(b) RETURN a.i, b.i, e.w ORDER BY a.i, b.i, e.w".into(),
        None,
    ));
    out.push((
        "MATCH (a)~[e]~(b) RETURN a.i, b.i, e.w ORDER BY a.i, b.i, e.w".into(),
        None,
    ));
    out.push(("MATCH (n) RETURN COUNT(*)".into(), None));
    out
}

/// What `text` gives in the transaction `tx`.
async fn in_tx(tx: &crate::Transaction, text: &str) -> Result<String, Error> {
    let mut st = tx.execute(text, Parameters::new()).await?;
    let mut rows = Vec::new();
    while let Some(r) = st.next().await? {
        rows.push(r);
    }
    Ok(shown(&rows))
}

lpg_test! {
    /// Random transactions write the same to a graph with indexes and a
    /// uniqueness constraint and to one without. Both then give the same
    /// answers, inside the transaction, after its end and after a reopen, and
    /// an index gives what a scan gives.
    async fn an_index_answers_as_a_scan_after_every_write(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let mut db = ctx.new_database().await;
        let mut s = session(&db, OWNER).await;
        for g in ["g1", "g2"] {
            rows(&s, &format!("CREATE GRAPH {g} ANY")).await;
        }
        let mut ids = Vec::new();
        for (kind, entity, token, props) in [
            (IndexKind::Range, Entity::Node, "P", &["k"][..]),
            (IndexKind::Range, Entity::Node, "Q", &["k"]),
            (IndexKind::Range, Entity::Node, "N", &["k", "i"]),
            (IndexKind::Range, Entity::Relationship, "K", &["w"]),
        ] {
            ids.push(s.create_index("/public/g1", kind, entity, token, props).await.unwrap());
        }
        for id in ids {
            db.engine_handle().wait_index(id).unwrap();
        }
        s.create_constraint("/public/g1", ConstraintKind::Unique, Entity::Node, "Q", &["v"]).await.unwrap();
        let mut rng = ctx.stream("writes");
        let mut uid = 1;
        let (mut committed, mut refused) = (0, 0);
        let reads = reads();
        let rounds = ctx.at_least(60);
        for round in 0..rounds {
            let tx = s.begin(TransactionOptions::default()).await.unwrap();
            let mut log = Vec::new();
            let mut failed = false;
            for _ in 0..rng.random_range(1..5) {
                let text = drawn_write(&mut rng, &mut uid);
                log.push(text.clone());
                let mut got = Vec::new();
                for g in ["g2", "g1"] {
                    got.push(in_tx(&tx, &format!("USE {g} {}", text.replace('#', g))).await.map_err(|e| e.code()));
                }
                if got[0].is_ok() && got[1] == Err("22N79") {
                    failed = true;
                    refused += 1;
                    break;
                }
                assert_eq!(got[0], Ok(String::new()), "{log:#?}");
                assert_eq!(got[0], got[1], "{log:#?}");
                for (q, scan) in [&reads[rng.random_range(0..reads.len())], &reads[rng.random_range(0..reads.len())]] {
                    let want = in_tx(&tx, &format!("USE g2 {q}")).await.unwrap();
                    assert_eq!(in_tx(&tx, &format!("USE g1 {q}")).await.unwrap(), want, "{q}\n{log:#?}");
                    if let Some(q) = scan {
                        assert_eq!(in_tx(&tx, &format!("USE g1 {q}")).await.unwrap(), want, "{q}\n{log:#?}");
                    }
                }
            }
            if failed || rng.random_range(0..4) == 0 {
                let _ = tx.rollback().await;
            } else {
                match tx.commit().await {
                    Ok(_) => committed += 1,
                    Err(e) => {
                        assert_eq!(e.code(), "22N79", "{log:#?}");
                        refused += 1;
                    }
                }
            }
            let reopen = round == rounds / 2 || round + 1 == rounds;
            if reopen {
                let location = db.inner.location.clone();
                drop(s);
                db.close().await.unwrap();
                db = ctx.open_database(&location).await;
                s = session(&db, OWNER).await;
            }
            if reopen || round % 10 == 0 {
                for (q, scan) in &reads {
                    let want = shown(&rows(&s, &format!("USE g2 {q}")).await);
                    assert_eq!(shown(&rows(&s, &format!("USE g1 {q}")).await), want, "{q}\n{log:#?}");
                    if let Some(q) = scan {
                        assert_eq!(shown(&rows(&s, &format!("USE g1 {q}")).await), want, "{q}\n{log:#?}");
                    }
                }
                let twice = "USE g1 MATCH (n:Q) WHERE n.v IS NOT NULL RETURN n.v AS v, COUNT(*) AS c GROUP BY v \
                             NEXT FILTER c > 1 RETURN COUNT(*) AS c";
                assert_eq!(int(&s, twice).await, 0);
                let report = db.check_integrity().await.unwrap();
                assert!(report.is_ok(), "{:?}\n{log:#?}", report.problems);
            }
        }
        // Which reads take an index depends on the statistics, but many do.
        let mut seeks = 0;
        for (q, _) in &reads {
            let plan = s.explain(&format!("USE g1 {q}"), Parameters::new()).await.unwrap();
            seeks += usize::from(format!("{plan:?}").contains("IndexSeek"));
        }
        assert!(seeks > 20, "{seeks} of {} reads take an index", reads.len());
        println!("{committed} committed, {refused} refused, {uid} nodes");
        assert!(committed > 10, "{committed} committed, {refused} refused");
    }
}

lpg_test! {
    /// The items of a row change its elements together, however many they are:
    /// the declared types and the constraints see what all of them leave.
    async fn the_items_of_a_row_are_written_together(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        s.create_constraint("/public/lpg", ConstraintKind::Unique, Entity::Node, "U", &["k"]).await.unwrap();
        rows(&s, "CREATE GRAPH c {(:A {i INT, s STRING(3)}), (:A&B {i INT, s STRING(9)})}").await;
        rows(&s, "USE c FOR i IN [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] INSERT (:A {i: i})").await;
        rows(&s, "FOR i IN [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] INSERT (:A {i: i, k: 1})").await;
        rows(&s, "INSERT (:U {k: 1})").await;
        let nodes: Vec<String> = (0..10).map(|i| format!("(n{i} {{i: {i}}})")).collect();
        let others = |item: &str| (1..10).map(|i| format!("n{i}{item}")).collect::<Vec<_>>().join(", ");
        let nodes = nodes.join(", ");
        let read = "MATCH (n {i: 0}) RETURN";
        check(&s, &[
            (&format!("USE c MATCH {nodes} SET n0.s = 'ab   ', {}, n0:B ;; USE c {read} n.s", others(".s = 'x'")), "'ab   '"),
            (&format!("USE c MATCH {nodes} SET n0.s = 'abcdef', {}, n0:B ;; USE c {read} n.s", others(".s = 'x'")), "'abcdef'"),
            (&format!("MATCH {nodes} SET n0:U, {}, n0.k = 2 ;; {read} n.k", others(".x = 1")), "2"),
            (&format!("MATCH {nodes} SET n0:U, {}", others(".x = 1")), "!22N79<22N80"),
        ]).await;
    }
}

lpg_test! {
    /// Constraints after changes, deletes and failed statements: what the
    /// graph holds decides, not what it held.
    async fn a_constraint_follows_the_writes(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let mut db = ctx.new_database().await;
        let mut s = session(&db, OWNER).await;
        let g = "/public/lpg";
        for (kind, entity, token, props) in [
            (ConstraintKind::Unique, Entity::Node, "P", &["k"][..]),
            (ConstraintKind::NodeKey, Entity::Node, "Q", &["a", "b"]),
            (ConstraintKind::Exists, Entity::Node, "R", &["x"]),
            (ConstraintKind::Unique, Entity::Relationship, "E", &["w"]),
            (ConstraintKind::Exists, Entity::Relationship, "F", &["w"]),
        ] {
            s.create_constraint(g, kind, entity, token, props).await.unwrap();
        }
        rows(&s, "INSERT (:P {i: 1, k: 1})-[:E {w: 1}]->(:P {i: 2, k: 2})~[:E {w: 2}]~(:Q {i: 3, a: 1, b: 1}), (:R {i: 4, x: 1})").await;
        let k = "MATCH (n) WHERE n.k IS NOT NULL RETURN n.i, n.k ORDER BY n.i";
        let cases = [
            // Each case is one transaction, committed; `want` is its first
            // failure, or what `read` gives.
            ("MATCH (p:P {k: 1}) DETACH DELETE p INSERT (:P {i: 1, k: 1})", k, "1, 1; 2, 2"),
            ("MATCH (p:P {k: 1}) DETACH DELETE p ;; INSERT (:P {i: 1, k: 1})", k, "1, 1; 2, 2"),
            ("INSERT (:P {i: 9, k: 1})", k, "!22N79"),
            ("INSERT (:P {i: 9, k: 1e0})", k, "!22N79"),
            ("INSERT (:P {i: 9, k: 5}), (:P {i: 10, k: 5})", k, "!22N79"),
            ("INSERT (:P {i: 9, k: 5}) ;; INSERT (:P {i: 10, k: 5})", k, "!22N79"),
            ("MATCH (p:P) SET p.k = 7", k, "!22N79"),
            ("MATCH (p:P) SET p.k = NULL", k, ""),
            ("MATCH (p:P {i: 1}) SET p.k = 1 ;; MATCH (p:P {i: 2}) SET p.k = 2", k, "1, 1; 2, 2"),
            ("MATCH (p:P {k: 1}) REMOVE p:P INSERT (:P {i: 9, k: 1})", k, "1, 1; 2, 2; 9, 1"),
            ("MATCH (p {i: 1}) SET p:P", k, "!22N79"),
            ("MATCH (p {i: 1}) SET p:P, p.k = 3", k, "1, 3; 2, 2; 9, 1"),
            ("MATCH (p:P {i: 9}) DELETE p ;; MATCH (p:P {k: 3}) SET p.k = 1", k, "1, 1; 2, 2"),
            ("MATCH (p:P {k: 1}) CALL (p) { SET p.k = 2 }", k, "!22N79"),
            ("FOR i IN [20, 21] CALL (i) { INSERT (:P {i: i, k: 9}) }", k, "!22N79"),
            // Node keys.
            ("INSERT (:Q {a: 1})", k, "!22N77"),
            ("MATCH (q:Q) SET q.b = NULL", k, "!22N77"),
            ("MATCH (q:Q) SET q = {i: 3}", k, "!22N77"),
            ("MATCH (q:Q) REMOVE q.a", k, "!22N77"),
            ("MATCH (p:P {i: 1}) SET p:Q", k, "!22N77"),
            ("INSERT (:Q {a: 1, b: 1M})", k, "!22N79"),
            ("MATCH (q:Q) SET q.b = 2 INSERT (:Q {a: 1, b: 1})", "MATCH (q:Q) RETURN q.i, q.b ORDER BY q.b", "NULL, 1; 3, 2"),
            // Existence, on nodes and edges.
            ("MATCH (r:R) REMOVE r.x", k, "!22N77"),
            ("MATCH (r:R) SET r.x = NULL", k, "!22N77"),
            ("MATCH (r:R) REMOVE r.x, r:R", "MATCH (r:R) RETURN COUNT(*)", "0"),
            ("MATCH (p:P {i: 1}) INSERT (p)-[:F]->(p)", k, "!22N77"),
            ("MATCH (p:P {i: 1}) INSERT (p)~[f:F {w: 1}]~(p) SET f = {}", k, "!22N77"),
            // Edges, directed or not.
            ("MATCH (p:P {i: 2}) INSERT (p)~[:E {w: 2}]~(p)", k, "!22N79"),
            ("MATCH ()~[e:E]~() DELETE e ;; MATCH (p:P {i: 2}) INSERT (p)~[:E {w: 2}]~(p)", "MATCH ()~[e:E]~() RETURN DISTINCT e.w", "2"),
            ("MATCH (p:P {i: 2}) DETACH DELETE p INSERT (n:P {i: 2, k: 2})-[:E {w: 2}]->(n)", "MATCH ()-[e:E]->() RETURN e.w", "2"),
        ];
        let mut wrong = Vec::new();
        for (texts, read, want) in cases {
            let tx = s.begin(TransactionOptions::default()).await.unwrap();
            let mut r = Ok(());
            for t in texts.split(" ;; ") {
                if r.is_ok() {
                    r = in_tx(&tx, t).await.map(|_| ());
                }
            }
            let r = match r {
                Ok(()) => tx.commit().await.map(|_| ()),
                Err(e) => {
                    let _ = tx.rollback().await;
                    Err(e)
                }
            };
            let got = match r {
                Ok(()) => shown(&rows(&s, read).await),
                Err(e) => format!("!{}", e.code()),
            };
            if got != want {
                wrong.push(format!("{texts}\n  got  {got}\n  want {want}"));
            }
            if texts == "MATCH (p:P) SET p.k = NULL" {
                rows(&s, "MATCH (p:P) SET p.k = p.i").await;
            }
            if texts.starts_with("MATCH (r:R) REMOVE r.x, r:R") {
                let location = db.inner.location.clone();
                drop(s);
                db.close().await.unwrap();
                db = ctx.open_database(&location).await;
                s = session(&db, OWNER).await;
            }
        }
        let report = db.check_integrity().await.unwrap();
        assert!(report.is_ok(), "{:?}", report.problems);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

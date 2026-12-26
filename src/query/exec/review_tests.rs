//! Tests of the review of sprint 14 for wrong rows: several graphs in one
//! statement, aggregates and groups, set operations, pages and correlated
//! subqueries, and an index against a scan. The rows were worked out by hand
//! from the rules of the technical specification; [`check`] runs each case in
//! memory and in the sorted modes.

use super::Params;
use super::feature_tests::{check, operators, outcome};
use super::spill_ops_tests::support_spill::MEMORY;
use super::tests::support::rows;
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::index::{Entity, SchemaKind};
use crate::storage::engine::Engine;
use crate::tx::tests::db;

/// The default graph holds `1 -10-> 2` and the graph `h` holds `1 -20-> 3`.
fn two_graphs(e: &Engine) {
    rows(e, "INSERT (:A {i: 1})-[:E {w: 10}]->(:A {i: 2})");
    rows(e, "CREATE GRAPH h ANY");
    rows(e, "USE h INSERT (:A {i: 1})-[:E {w: 20}]->(:A {i: 3})");
    rows(e, "CREATE SCHEMA /s");
    rows(e, "CREATE GRAPH /s/h ANY");
    rows(e, "USE /s/h INSERT (:A {i: 9})");
}

#[test]
fn reads_of_several_graphs() {
    let (_d, e) = db();
    two_graphs(&e);
    check(
        &e,
        &[
            (
                "MATCH (a:A) RETURN SUM(a.i) AS s UNION ALL USE h MATCH (a:A) RETURN SUM(a.i) AS s",
                "3; 4",
            ),
            (
                "USE h MATCH (a:A) RETURN SUM(a.i) AS s UNION ALL MATCH (a:A) RETURN SUM(a.i) AS s UNION ALL USE /s/h MATCH (a:A) RETURN SUM(a.i) AS s",
                "3; 4; 9",
            ),
            (
                "USE h MATCH (a:A) RETURN a NEXT USE h MATCH (a)-[e]->(b) RETURN a.i, b.i, e.w",
                "1, 3, 20",
            ),
            (
                "USE h MATCH (a:A {i: 1}) RETURN a NEXT MATCH (b:A {i: 1}) RETURN a = b, a.i = b.i, SAME(a, b), ALL_DIFFERENT(a, b)",
                "FALSE, TRUE, FALSE, TRUE",
            ),
            (
                "USE h MATCH (a) RETURN a NEXT MATCH (a)-[e]->(b) RETURN COUNT(*)",
                "0",
            ),
            (
                "USE h MATCH (a) RETURN a NEXT MATCH ANY (x)-[e]->{0,2}(a) RETURN COUNT(*)",
                "0",
            ),
            (
                "USE h MATCH (a) RETURN a NEXT MATCH (x)-[e]->{0,2}(a) RETURN COUNT(*)",
                "0",
            ),
            (
                "USE h MATCH ()-[e]->() RETURN e NEXT MATCH (x)-[e]->(y) RETURN COUNT(*)",
                "0",
            ),
            (
                "USE h MATCH (a:A {i: 1}) RETURN a NEXT OPTIONAL MATCH (a)-[e]->(b) RETURN a.i, b.i, e",
                "1, NULL, NULL",
            ),
            (
                "SELECT x.i AS i, y.i AS j FROM lpg MATCH (x:A), h MATCH (y:A) WHERE x.i = y.i",
                "1, 1",
            ),
            (
                "SELECT COUNT(*) AS c FROM lpg MATCH (x:A), h MATCH (x)",
                "0",
            ),
            (
                "SELECT COUNT(*) AS c FROM lpg MATCH (x:A), h MATCH (y), lpg MATCH (x)-[e]->(z)",
                "2",
            ),
            (
                "USE lpg MATCH (a:A) USE h MATCH (b:A) WHERE b.i = a.i RETURN a.i",
                "1",
            ),
            (
                "USE lpg MATCH (a:A) USE h MATCH (a)-[e]->(b) RETURN COUNT(*)",
                "0",
            ),
            (
                "USE lpg MATCH (a:A) USE h MATCH (b:A) USE lpg MATCH (a)-[e]->(c) RETURN COUNT(*), SUM(e.w)",
                "2, 20",
            ),
            (
                "MATCH (a:A) WHERE EXISTS { USE h MATCH (b:A) WHERE b.i = a.i RETURN b } RETURN a.i",
                "1",
            ),
            (
                "MATCH (a:A) WHERE EXISTS { USE h MATCH (a) RETURN a } RETURN a.i",
                "",
            ),
            (
                "MATCH (a:A) WHERE EXISTS { USE h MATCH (b:A) RETURN b } AND EXISTS { MATCH (a)-[]->() } RETURN a.i",
                "1",
            ),
            (
                "MATCH (a:A) RETURN a.i, VALUE { USE h MATCH (b:A) RETURN SUM(b.i + a.i) } AS s",
                "1, 6; 2, 8",
            ),
            (
                "FOR x IN [1, 2] RETURN VALUE { USE h MATCH (b:A) RETURN SUM(b.i) } + VALUE { MATCH (b:A) RETURN SUM(b.i) } + x",
                "8; 9",
            ),
            (
                "MATCH (a:A) CALL (a) { USE h MATCH (b:A) WHERE b.i <> a.i RETURN COUNT(*) AS c } RETURN a.i, c",
                "1, 1; 2, 2",
            ),
            (
                "MATCH (a:A) CALL (a) { USE h MATCH (b:A) WHERE b.i <> a.i RETURN COUNT(*) AS c } MATCH (z:A) RETURN COUNT(*), SUM(z.i), SUM(c)",
                "4, 6, 6",
            ),
            (
                "MATCH (a:A) CALL (a) { USE h MATCH (a) RETURN COUNT(*) AS c } RETURN SUM(c)",
                "0",
            ),
            (
                "USE h MATCH (a:A) CALL (a) { MATCH (a)-[e]->(b) RETURN e.w AS w } RETURN a.i, w",
                "1, 20",
            ),
            (
                "MATCH (a:A) RETURN a UNION ALL USE h MATCH (a:A) RETURN a UNION ALL MATCH (a:A) RETURN a NEXT RETURN COUNT(DISTINCT a), COUNT(a), SUM(a.i)",
                "4, 6, 10",
            ),
            (
                "MATCH (a:A) RETURN a UNION USE h MATCH (a:A) RETURN a UNION MATCH (a:A) RETURN a NEXT RETURN COUNT(a), SUM(a.i)",
                "4, 7",
            ),
            (
                "MATCH (a:A) RETURN a INTERSECT USE h MATCH (a:A) RETURN a NEXT RETURN COUNT(*)",
                "0",
            ),
            (
                "MATCH (a:A) RETURN a EXCEPT USE h MATCH (a:A) RETURN a NEXT RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (a:A) RETURN a UNION ALL USE h MATCH (a:A) RETURN a NEXT MATCH (a)-[e]->(b) RETURN e.w",
                "10",
            ),
            (
                "MATCH (a:A) RETURN a UNION ALL USE h MATCH (a:A) RETURN a NEXT USE h MATCH (a)-[e]->(b) RETURN e.w",
                "20",
            ),
            (
                "MATCH (a:A) RETURN a UNION ALL USE h MATCH (a:A) RETURN a NEXT RETURN a.i, COUNT(*) AS c GROUP BY a",
                "1, 1; 1, 1; 2, 1; 3, 1",
            ),
            (
                "USE h MATCH p = (a)-[e]->(b) RETURN p NEXT FOR x IN ELEMENTS(p) RETURN x IS LABELED A, x.i, x.w",
                "FALSE, NULL, 20; TRUE, 1, NULL; TRUE, 3, NULL",
            ),
            (
                "USE h MATCH p = (a)-[e]->(b) RETURN p NEXT FOR x IN ELEMENTS(p) FILTER x IS LABELED A MATCH (x) RETURN COUNT(*)",
                "0",
            ),
            (
                "USE h MATCH p = (a)-[e]->(b) RETURN p NEXT USE h FOR x IN ELEMENTS(p) FILTER x IS LABELED A MATCH (x) RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (a:A {i: 1}) RETURN a NEXT USE h MATCH (b)-[e]->(c) RETURN a IS SOURCE OF e, b IS SOURCE OF e, c IS DESTINATION OF e",
                "FALSE, TRUE, TRUE",
            ),
            (
                "USE CURRENT_GRAPH MATCH (a:A) USE h MATCH (b:A) USE CURRENT_GRAPH MATCH (a)-[e]->(c) RETURN COUNT(*), SUM(e.w)",
                "2, 20",
            ),
            (
                "USE h { USE CURRENT_GRAPH MATCH (a:A) USE lpg MATCH (b:A) USE CURRENT_GRAPH MATCH (a)-[e]->(c) RETURN COUNT(*), SUM(e.w) }",
                "2, 40",
            ),
            (
                "SELECT COUNT(*) AS c, SUM(e.w) AS s FROM CURRENT_GRAPH MATCH (x:A), h MATCH (y), CURRENT_GRAPH MATCH (x)-[e]->(z)",
                "2, 20",
            ),
            (
                "SELECT SUM(b.i) AS s FROM h MATCH (a:A {i: 3}), CURRENT_GRAPH MATCH (b:A)",
                "3",
            ),
            // `WHERE` after `FROM` is a `FILTER` after the same parts.
            (
                "SELECT x.i FROM h MATCH (x:A) WHERE EXISTS { MATCH (x)-[]->(y) WHERE y.i = 3 }",
                "1",
            ),
            (
                "SELECT x.i FROM h MATCH (x:A) WHERE VALUE { MATCH (a) RETURN SUM(a.i) } = 4",
                "1; 3",
            ),
            (
                "SELECT x.i AS i, VALUE { MATCH (a) RETURN SUM(a.i) } AS s FROM h MATCH (x:A) ORDER BY i",
                ">1, 4; 3, 4",
            ),
            (
                "SELECT COUNT(*) AS c FROM h MATCH (x:A), lpg MATCH (y:A) WHERE VALUE { MATCH (a) RETURN SUM(a.i) } = 3",
                "4",
            ),
            (
                "USE h MATCH (x:A) USE lpg MATCH (y:A) FILTER VALUE { MATCH (a) RETURN SUM(a.i) } = 3 RETURN COUNT(*) AS c",
                "4",
            ),
            (
                "SELECT COUNT(*) AS c FROM lpg MATCH (x:A), h MATCH (y:A) WHERE VALUE { MATCH (a) RETURN SUM(a.i) } = 3",
                "0",
            ),
            (
                "USE lpg MATCH (x:A) USE h MATCH (y:A) FILTER VALUE { MATCH (a) RETURN SUM(a.i) } = 3 RETURN COUNT(*) AS c",
                "0",
            ),
            (
                "SELECT COUNT(*) AS c FROM h MATCH (x:A), lpg MATCH (y:A) WHERE EXISTS { MATCH (x)-[]->() }",
                "0",
            ),
            (
                "USE h MATCH (x:A) USE lpg MATCH (y:A) FILTER EXISTS { MATCH (x)-[]->() } RETURN COUNT(*) AS c",
                "0",
            ),
            (
                "SELECT COUNT(*) AS c FROM h MATCH (x:A), lpg MATCH (y:A) WHERE EXISTS { USE h MATCH (x)-[]->() }",
                "2",
            ),
            ("AT /s USE h MATCH (a:A) RETURN a.i", "9"),
            ("AT /s MATCH (a:A) RETURN a.i", "1; 2"),
            (
                "CALL { AT /s USE h MATCH (a:A) RETURN a.i AS i } RETURN i NEXT USE h MATCH (b:A) RETURN i, b.i",
                "9, 1; 9, 3",
            ),
            (
                "GRAPH g = h MATCH (a:A) RETURN SUM(a.i) AS s UNION ALL USE g MATCH (a:A) RETURN SUM(a.i) AS s",
                "3; 4",
            ),
            (
                "MATCH (a:A) CALL (a) { GRAPH g = h USE g MATCH (b:A) WHERE b.i > a.i RETURN COUNT(*) AS c } RETURN a.i, c",
                "1, 1; 2, 1",
            ),
        ],
    );
}

#[test]
fn writes_of_several_graphs() {
    let (_d, e) = db();
    two_graphs(&e);
    let sums = "MATCH (a) RETURN COUNT(*) AS c, SUM(a.i) AS s UNION ALL USE h MATCH (a) RETURN COUNT(*) AS c, SUM(a.i) AS s";
    let cases: Vec<(String, &str)> = [
        ("MATCH (a:A) RETURN a.i AS i NEXT USE h INSERT (:C {i: i})", ">2, 3; 4, 7"),
        ("MATCH (a:A) USE h INSERT (:C {i: a.i})", "42001"),
        ("USE h MATCH (a:A) SET a.i = a.i + 10", ">2, 3; 2, 24"),
        ("USE h MATCH (a:A) REMOVE a.i", ">2, 3; 2, NULL"),
        ("USE h MATCH (a:A) DETACH DELETE a", ">2, 3; 0, NULL"),
        ("MATCH (a:A) DETACH DELETE a", ">0, NULL; 2, 4"),
        ("USE h MATCH (a:A) RETURN SUM(a.i) AS t NEXT MATCH (b:A) SET b.i = b.i + t", ">2, 11; 2, 4"),
        ("USE h MATCH (a:A) DETACH DELETE a NEXT MATCH (b:A {i: 1}) INSERT (b)-[:E]->(:A {i: 5})", ">3, 8; 0, NULL"),
        ("FOR x IN [1, 2] CALL (x) { USE h INSERT (:C {i: x}) } INSERT (:C {i: x * 100})", ">4, 303; 4, 7"),
    ].into_iter().map(|(t, w)| (format!("{t} ;; {sums}"), w)).collect();
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&e, &cases);
}

/// rmp #616: such a write fails, in memory and with a spill, wherever the row
/// with the element stands and however its graph is named.
#[test]
fn writes_to_elements_of_another_graph() {
    let (_d, e) = db();
    two_graphs(&e);
    let node = "USE h MATCH (a:A) RETURN a NEXT ";
    let own_first = "MATCH (a:A) RETURN a, 1 AS o UNION ALL USE h MATCH (a:A) RETURN a, 2 AS o NEXT RETURN a ORDER BY o NEXT ";
    let late = "CREATE GRAPH k ANY NEXT USE k INSERT (:A {i: 7})-[:E]->(:A {i: 8}) NEXT ";
    let mut cases: Vec<(String, &str)> = Vec::new();
    for write in [
        "SET a.i = 0",
        "SET a = {i: 0}",
        "SET a:B",
        "REMOVE a.i",
        "REMOVE a:A",
        "DELETE a",
        "DETACH DELETE a",
    ] {
        cases.push((format!("{node}{write}"), "22G03"));
        // The first node of the graph in use still has its edge.
        let first = if write == "DELETE a" {
            "G1001"
        } else {
            "22G03"
        };
        cases.push((format!("{own_first}{write}"), first));
        cases.push((
            format!("{late}USE k MATCH (a) RETURN a NEXT {write}"),
            "22G03",
        ));
        cases.push((
            format!("{late}MATCH (a:A) RETURN a NEXT USE k {write}"),
            "22G03",
        ));
        cases.push((
            format!("MATCH (a:A) RETURN a NEXT USE h MATCH (b:A) {write}"),
            "22G03",
        ));
    }
    for (text, want) in [
        ("USE h MATCH p = ()-[]->() RETURN p NEXT DELETE p", "22G03"),
        (
            "USE h MATCH p = ()-[]->() RETURN p NEXT DETACH DELETE p",
            "22G03",
        ),
        ("USE h MATCH ()-[e]->() RETURN e NEXT SET e.w = 0", "22G03"),
        ("USE h MATCH ()-[e]->() RETURN e NEXT REMOVE e.w", "22G03"),
        ("USE h MATCH ()-[e]->() RETURN e NEXT DELETE e", "22G03"),
        // NULL is left alone, and a second DELETE changes nothing.
        ("OPTIONAL MATCH (a:None) SET a.i = 0 RETURN a", "NULL"),
        ("OPTIONAL MATCH (a:None) DELETE a RETURN 1 AS x", "1"),
        (
            "MATCH (a:A) DETACH DELETE a, a ;; MATCH (a) RETURN COUNT(*)",
            "0",
        ),
        (
            "MATCH (a:A), (b:A) DETACH DELETE a, b ;; USE h MATCH (a) RETURN COUNT(*)",
            "2",
        ),
        (
            "USE h MATCH (a:A) RETURN a NEXT USE h SET a.i = 5 ;; USE h MATCH (a) RETURN SUM(a.i)",
            "10",
        ),
    ] {
        cases.push((text.to_owned(), want));
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&e, &cases);
}

/// rmp #621, #615: `SET` and `REMOVE` write an element that a variable of
/// `FOR`, `LET` or a definition holds, and `INSERT` joins a node to it.
#[test]
fn writes_to_elements_held_as_values() {
    let (_d, e) = db();
    two_graphs(&e);
    check(
        &e,
        &[
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns SET n.i = n.i + 10 ;; MATCH (a) RETURN a.i ORDER BY a.i",
                ">11; 12",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns SET n = {i: 5} ;; MATCH (a) RETURN a.i ORDER BY a.i",
                ">5; 5",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns SET n:L ;; MATCH (a:L) RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns REMOVE n.i ;; MATCH (a) RETURN COUNT(a.i)",
                "0",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns REMOVE n:A ;; MATCH (a:A) RETURN COUNT(*)",
                "0",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns || ns SET n.c = COALESCE(n.c, 0) + 1 ;; MATCH (a) RETURN SUM(a.c)",
                "2",
            ),
            (
                "MATCH (n) LET m = n SET m.i = 0 ;; MATCH (a) RETURN a.i ORDER BY a.i",
                ">0; 0",
            ),
            (
                "MATCH (a) LET m = a SET a.i = a.i * 2, m.j = a.i ;; MATCH (a) RETURN a.i, a.j ORDER BY a.i",
                ">2, 1; 4, 2",
            ),
            ("MATCH (a) LET m = a SET a.i = 1, m.i = 2", "22G0M"),
            (
                "VALUE n = VALUE { MATCH (a:A {i: 1}) RETURN a } SET n.i = 50, n.j = 1 ;; MATCH (a) RETURN a.i ORDER BY a.i",
                ">2; 50",
            ),
            (
                "VALUE n = VALUE { MATCH (a:A {i: 1}) RETURN a } REMOVE n.i ;; MATCH (a) RETURN SUM(a.i)",
                "2",
            ),
            (
                "MATCH ()-[e]->() RETURN COLLECT_LIST(e) AS es NEXT FOR e IN es SET e.w = 7 ;; MATCH ()-[e]->() RETURN SUM(e.w)",
                "7",
            ),
            (
                "MATCH ()-[e]->() RETURN COLLECT_LIST(e) AS es NEXT FOR e IN es REMOVE e.w ;; MATCH ()-[e]->() RETURN COUNT(e.w)",
                "0",
            ),
            (
                "MATCH ()-[e]->() RETURN COLLECT_LIST(e) AS es NEXT FOR e IN es SET e:L",
                "22G03",
            ),
            ("FOR n IN [NULL] MATCH (n) RETURN n", ""),
            (
                "FOR n IN [NULL] OPTIONAL MATCH (n)-[e]->() RETURN n, e",
                "NULL, NULL",
            ),
            ("LET n = NULL SET n.i = 1 RETURN n", "NULL"),
            ("FOR n IN [NULL] REMOVE n:A RETURN n", "NULL"),
            ("LET n = 1 SET n.i = 1", "42000"),
            ("FOR n IN [1, 2] REMOVE n.i", "42000"),
            ("MATCH (a) LET n = a.i SET n.x = 1", "22G03"),
            ("MATCH p = ()-[]->() SET p.x = 1", "42000"),
            ("MATCH (a:A) LET m = a DETACH DELETE a SET m.i = 1", "22G11"),
            (
                "USE h MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns SET n.i = 0",
                "22G03",
            ),
            // `INSERT` (rmp #615).
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns INSERT (n)-[:K]->(:Q) ;; MATCH (:A)-[:K]->(:Q) RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns MATCH (n) INSERT (n)-[:K]->(:Q) ;; MATCH (:A)-[:K]->(:Q) RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns INSERT (n)~[:K]~(:Q) ;; MATCH (:A)~[:K]~(:Q) RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (a) LET m = a INSERT (m)-[:K]->(m) ;; MATCH (a)-[:K]->(a) RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (a:A) LET m = a CALL (m) { INSERT (m)-[:K]->(:Q) } ;; MATCH (:A)-[:K]->(:Q) RETURN COUNT(*)",
                "2",
            ),
            (
                "VALUE n = VALUE { MATCH (a:A {i: 1}) RETURN a } INSERT (n)-[:K]->(:Q)",
                "42000",
            ),
            ("LET n = NULL INSERT (n)-[:K]->(:Q)", "22004"),
            ("OPTIONAL MATCH (n:None) INSERT (n)-[:K]->(:Q)", "22004"),
            ("LET n = 1 INSERT (n)-[:K]->(:Q)", "42000"),
            ("MATCH (a) LET n = a.i INSERT (n)-[:K]->(:Q)", "22G03"),
            (
                "MATCH ()-[e]->() RETURN COLLECT_LIST(e) AS es NEXT FOR e IN es INSERT (e)-[:K]->(:Q)",
                "22G03",
            ),
            (
                "MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns INSERT (n:L)-[:K]->(:Q)",
                "42000",
            ),
            (
                "MATCH (a:A) LET m = a DETACH DELETE a INSERT (m)-[:K]->(:Q)",
                "G1002",
            ),
            (
                "USE h MATCH (n) RETURN COLLECT_LIST(n) AS ns NEXT FOR n IN ns INSERT (n)-[:K]->(:Q)",
                "G1003",
            ),
        ],
    );
}

#[test]
fn aggregates_and_groups() {
    let (_d, e) = db();
    two_graphs(&e);
    check(
        &e,
        &[
            (
                "FOR x IN [1, 1.0, 1E0, 2] RETURN COUNT(DISTINCT x), SUM(DISTINCT x), CARDINALITY(COLLECT_LIST(DISTINCT x)), COUNT(x)",
                "2, 3, 2, 4",
            ),
            (
                "FOR x IN [1, 2, 1.0, 1E0, 2.00] RETURN x = 1 AS one, COUNT(*) AS c GROUP BY x",
                "FALSE, 2; TRUE, 3",
            ),
            (
                "FOR x IN [1, 2, 1.0, 1E0, 2.00] RETURN x, COUNT(*) AS c GROUP BY x",
                ">1, 3; 2, 2",
            ),
            (
                "FOR x IN [0E0 / 0E0, 0E0 / 0E0, 1, 0E0 / 0E0] RETURN COUNT(DISTINCT x), COUNT(x), MAX(x) = MAX(x), MIN(x)",
                "2, 4, FALSE, 1",
            ),
            (
                "FOR x IN [-0E0, 0, 0E0, 0.00] RETURN COUNT(DISTINCT x)",
                "1",
            ),
            (
                "FOR x IN [NULL, 1, NULL] RETURN x, COUNT(*) AS c, COUNT(x) AS d GROUP BY x",
                ">NULL, 2, 0; 1, 1, 1",
            ),
            (
                "FOR x IN [] RETURN COUNT(*), COUNT(x), SUM(x), AVG(x), MIN(x), MAX(x), CARDINALITY(COLLECT_LIST(x)), PERCENTILE_CONT(x, 0.5), PERCENTILE_DISC(x, 0.5), STDDEV_POP(x), STDDEV_SAMP(x), COUNT(DISTINCT x)",
                "0, 0, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL, NULL, 0",
            ),
            ("FOR x IN [] RETURN x, COUNT(*) AS c GROUP BY x", ""),
            (
                "FOR x IN [NULL, NULL] RETURN SUM(x), COUNT(DISTINCT x), CARDINALITY(COLLECT_LIST(DISTINCT x)), PERCENTILE_DISC(x, 0.5)",
                "NULL, 0, 0, NULL",
            ),
            (
                "FOR x IN [1, 1, 2] RETURN SUM(x), SUM(DISTINCT x), COUNT(x), COUNT(DISTINCT x), CARDINALITY(COLLECT_LIST(x))",
                "4, 3, 3, 2, 3",
            ),
            (
                "FOR x IN [1, 1, 2] FOR y IN [5, 5] RETURN SUM(DISTINCT x), SUM(DISTINCT y), SUM(x), SUM(y), COUNT(DISTINCT x + y)",
                "3, 5, 8, 30, 2",
            ),
            (
                "MATCH (a)-[e]->(b) RETURN SUM(a.i), SUM(b.i), COUNT(DISTINCT a.i), MAX(e.w) - MIN(a.i)",
                "1, 2, 1, 9",
            ),
            (
                "SELECT x AS y, COUNT(*) AS x FROM { FOR x IN [1, 1, 2] RETURN x } GROUP BY x HAVING x > 1",
                "2, 1",
            ),
            (
                "SELECT x AS y, COUNT(*) AS x FROM { FOR x IN [1, 1, 2] RETURN x } GROUP BY x HAVING COUNT(*) > 1",
                "1, 2",
            ),
            (
                "SELECT -x AS x, COUNT(*) AS c FROM { FOR x IN [1, 1, 2] RETURN x } GROUP BY x HAVING SUM(x) = 2 ORDER BY x",
                ">-2, 1; -1, 2",
            ),
            (
                "SELECT DISTINCT COUNT(*) AS c FROM { FOR x IN [1, 1, 2, 2, 3] RETURN x } GROUP BY x ORDER BY c",
                ">1; 2",
            ),
            (
                "SELECT COUNT(*) AS c FROM { FOR x IN [1, 2] RETURN x } HAVING COUNT(*) > 2",
                "",
            ),
            (
                "FOR x IN [3, 1, 2] RETURN x AS y, -x AS x ORDER BY x",
                ">3, -3; 2, -2; 1, -1",
            ),
            (
                "FOR x IN [1, 1, 5] RETURN COUNT(*) AS x, x AS k GROUP BY k ORDER BY SUM(x) DESC",
                ">1, 5; 2, 1",
            ),
            (
                "FOR x IN [1, 1, 5] RETURN x AS k, COUNT(*) AS c ORDER BY c, k",
                ">5, 1; 1, 2",
            ),
            (
                "FOR x IN [1, 2, 2, 3] RETURN PERCENTILE_DISC(x, 0.5), PERCENTILE_CONT(x, 0.5) = 2, PERCENTILE_DISC(x, 0), PERCENTILE_DISC(x, 1), PERCENTILE_DISC(DISTINCT x, 0.5), PERCENTILE_CONT(DISTINCT x, 0.75) = 2.5",
                "2, TRUE, 1, 3, 2, TRUE",
            ),
            (
                "FOR x IN [4, NULL, 1, 3, 2] RETURN PERCENTILE_DISC(x, 0.5), PERCENTILE_CONT(x, 0.5) = 2.5, PERCENTILE_DISC(x, 0.51)",
                "2, TRUE, 3",
            ),
            (
                "FOR x IN [2, 1, 1.0, 1E0] RETURN PERCENTILE_DISC(x, 0.75), PERCENTILE_DISC(x, 0.76), PERCENTILE_DISC(DISTINCT x, 0.75)",
                "1.0, 2, 2",
            ),
            (
                "FOR x IN [1, 1.0, 2] RETURN COUNT(*) AS c, VALUE { FOR y IN [1, 2, 3] FILTER y > x RETURN COUNT(*) } AS v GROUP BY x",
                "1, 1; 2, 2",
            ),
            (
                "FOR x IN [[1, 2.0], [1.0, 2], [2, 1]] RETURN x, COUNT(*) AS c GROUP BY x",
                ">[1, DECIMAL '2.0'], 2; [2, 1], 1",
            ),
            (
                "FOR x IN [RECORD {a: 1, b: NULL}, RECORD {b: NULL, a: 1.0}] RETURN COUNT(DISTINCT x)",
                "1",
            ),
            (
                "FOR x IN [DURATION 'P1D', DURATION 'PT24H', DURATION 'P1D'] RETURN COUNT(DISTINCT x)",
                "2",
            ),
            (
                "FOR x IN [X'31', '1', 1, TRUE, X'31'] RETURN COUNT(DISTINCT x), COUNT(x)",
                "4, 5",
            ),
            (
                "FOR x IN [ZONED_DATETIME('2024-01-01T12:00:00+01:00'), ZONED_DATETIME('2024-01-01T11:00:00+00:00')] RETURN COUNT(DISTINCT x)",
                "2",
            ),
            (
                "FOR x IN [9007199254740993, 9007199254740992, 9007199254740992E0] RETURN COUNT(DISTINCT x)",
                "2",
            ),
            ("FOR x IN [0.1, 0.1E0, 0.10] RETURN COUNT(DISTINCT x)", "2"),
            (
                "MATCH (a:A) RETURN CASE WHEN COUNT(*) > 1 THEN SUM(a.i) ELSE 0 END AS v",
                "3",
            ),
            (
                "MATCH (a)-[e]->(b) RETURN a.i + b.i AS s, COUNT(*) AS c, MAX(e.w)",
                "3, 1, 10",
            ),
            (
                "MATCH (a:A) RETURN a AS m, COUNT(*) + a.i AS c NEXT RETURN SUM(c)",
                "5",
            ),
            (
                "FOR x IN [1, 2, 3, 4] RETURN MOD(x, 2) AS m, SUM(x) AS s GROUP BY m HAVING s > 4",
                "42001",
            ),
            (
                "FOR x IN [2, 1, 2] RETURN DISTINCT x, -x AS y ORDER BY y",
                ">2, -2; 1, -1",
            ),
            (
                "FOR x IN [2, 1, 2] LET y = x RETURN COUNT(DISTINCT y) AS y, SUM(DISTINCT x) AS x",
                "2, 3",
            ),
        ],
    );
}

#[test]
fn set_operations() {
    let (_d, e) = db();
    two_graphs(&e);
    check(
        &e,
        &[
            (
                "FOR x IN [1, 1, 1, 2] RETURN x EXCEPT ALL FOR x IN [1] RETURN x",
                "1; 1; 2",
            ),
            (
                "FOR x IN [1, 1, 1, 2] RETURN x INTERSECT ALL FOR x IN [1, 1, 3] RETURN x",
                "1; 1",
            ),
            (
                "FOR x IN [1, 1, 1, 2] RETURN x EXCEPT ALL FOR x IN [1, 1, 1, 1, 2, 2] RETURN x",
                "",
            ),
            (
                "FOR x IN [1, 1, 1, 2] RETURN x EXCEPT ALL FOR x IN [1.0, 1E0, 3] RETURN x",
                "1; 2",
            ),
            (
                "FOR x IN [1, 1, 2] RETURN x EXCEPT FOR x IN [2.0] RETURN x",
                "1",
            ),
            (
                "RETURN 1 AS x UNION RETURN 1.0 AS x UNION RETURN 1E0 AS x NEXT RETURN COUNT(*)",
                "1",
            ),
            ("RETURN NULL AS x INTERSECT RETURN NULL AS x", "NULL"),
            ("RETURN NULL AS x EXCEPT RETURN NULL AS x", ""),
            (
                "RETURN RECORD {a: 1, b: 2} AS r INTERSECT RETURN RECORD {b: 2.0, a: 1} AS r NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "RETURN RECORD {a: 1} AS r UNION RETURN RECORD {b: 1} AS r NEXT RETURN COUNT(*)",
                "2",
            ),
            (
                "RETURN [1, 2.0] AS r INTERSECT RETURN [1.0, 2] AS r NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "RETURN [1, NULL] AS r INTERSECT RETURN [1.0, NULL] AS r NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "RETURN [] AS r UNION RETURN [NULL] AS r UNION RETURN NULL AS r NEXT RETURN COUNT(*)",
                "3",
            ),
            (
                "RETURN 1 AS r UNION RETURN '1' AS r UNION RETURN X'31' AS r UNION RETURN TRUE AS r NEXT RETURN COUNT(*)",
                "4",
            ),
            (
                "RETURN DATE '2024-01-01' AS r UNION RETURN TIMESTAMP '2024-01-01T00:00:00' AS r UNION RETURN '2024-01-01' AS r NEXT RETURN COUNT(*)",
                "3",
            ),
            (
                "RETURN 0E0 / 0E0 AS r INTERSECT RETURN 0E0 / 0E0 AS r NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "RETURN -0E0 AS r INTERSECT RETURN 0 AS r NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "MATCH p = (a)-[e]->(b) RETURN p INTERSECT MATCH p = (a)-[e]->(b) RETURN p NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "MATCH p = (a)-[e]->(b) RETURN p EXCEPT MATCH p = (b)<-[e]-(a) RETURN p NEXT RETURN COUNT(*)",
                "1",
            ),
            (
                "MATCH p = (a)-[e]->(b) RETURN p INTERSECT USE h MATCH p = (a)-[e]->(b) RETURN p NEXT RETURN COUNT(*)",
                "0",
            ),
            (
                "RETURN 1 AS a, 2 AS b UNION ALL RETURN 3 AS b, 4 AS a",
                "1, 2; 4, 3",
            ),
            (
                "RETURN 1 AS a, 2 AS b INTERSECT RETURN 2 AS b, 1 AS a",
                "1, 2",
            ),
            (
                "FOR x IN [1, 2] RETURN x NEXT RETURN x AS y UNION ALL RETURN x * 10 AS y",
                "1; 10; 2; 20",
            ),
            (
                "{ VALUE c = 5 FOR x IN [1, 2] RETURN c + x AS y } UNION ALL FOR x IN [1, 2, 3] RETURN VALUE { RETURN x } AS y",
                "1; 2; 3; 6; 7",
            ),
            ("FOR x IN [] RETURN x OTHERWISE RETURN 7 AS x", "7"),
        ],
    );
}

#[test]
fn pages_and_correlated_subqueries() {
    let (_d, e) = db();
    two_graphs(&e);
    check(
        &e,
        &[
            (
                "FOR i IN [1, 2, 3, 4, 5, 6] RETURN i ORDER BY MOD(i, 2) OFFSET 1 LIMIT 3",
                ">4; 6; 1",
            ),
            (
                "FOR i IN [1, 2, 3, 4, 5, 6] RETURN i ORDER BY MOD(i, 2) DESC OFFSET 2 LIMIT 2",
                ">5; 2",
            ),
            (
                "FOR i IN [1, 2, 3, 4, 5, 6] RETURN i ORDER BY MOD(i, 2) OFFSET 4",
                ">3; 5",
            ),
            (
                "FOR i IN [1, 2, 3, 4, 5, 6] RETURN i ORDER BY MOD(i, 2) OFFSET 1 LIMIT 3 NEXT RETURN SUM(i), COUNT(*)",
                "11, 3",
            ),
            (
                "FOR i IN [3, NULL, 1] RETURN i ORDER BY i NULLS FIRST LIMIT 2",
                ">NULL; 1",
            ),
            (
                "FOR i IN [3, NULL, 1] RETURN i ORDER BY i DESC NULLS LAST OFFSET 1",
                ">1; NULL",
            ),
            (
                "FOR x IN [1, 2, 3, 4] ORDER BY x DESC OFFSET 1 LIMIT 2 RETURN SUM(x), COUNT(*)",
                "5, 2",
            ),
            (
                "FOR x IN [2, 1, 2, 3, 1] RETURN DISTINCT x ORDER BY x OFFSET 1 LIMIT 1",
                ">2",
            ),
            ("FOR x IN [1] RETURN x LIMIT 0 NEXT RETURN COUNT(*)", "0"),
            (
                "FOR x IN [1, 2] RETURN x OFFSET 5 NEXT RETURN COUNT(*)",
                "0",
            ),
            (
                "FOR x IN [3, 1, 2] RETURN x, VALUE { RETURN x * 2 } AS d ORDER BY x LIMIT 2",
                ">1, 2; 2, 4",
            ),
            (
                "FOR x IN [3, 1, 2] RETURN x ORDER BY VALUE { RETURN -x } LIMIT 2",
                ">3; 2",
            ),
            (
                "FOR x IN [3, 1, 2] RETURN x * 2 AS x ORDER BY x DESC LIMIT 2",
                ">6; 4",
            ),
            (
                "FOR x IN [1, 2, 3] CALL (x) { FOR y IN [3, 1, 2] FILTER y <= x RETURN y ORDER BY y DESC LIMIT 1 } RETURN x, y",
                "1, 1; 2, 2; 3, 3",
            ),
            (
                "FOR x IN [1, 2, 3] CALL (x) { FOR y IN [3, 1, 2] FILTER y <= x RETURN y ORDER BY y DESC OFFSET 1 LIMIT 1 } RETURN x, y",
                "2, 1; 3, 2",
            ),
            (
                "FOR x IN [1, 2, 3] OPTIONAL CALL (x) { FOR y IN [3, 1, 2] FILTER y <= x RETURN y ORDER BY y DESC OFFSET 1 LIMIT 1 } RETURN x, y",
                "1, NULL; 2, 1; 3, 2",
            ),
            (
                "OPTIONAL MATCH (z:None) CALL (z) { MATCH (z)-[]->(b) RETURN COUNT(*) AS c } RETURN c",
                "0",
            ),
            (
                "OPTIONAL MATCH (z:None) OPTIONAL CALL (z) { MATCH (z)-[]->(b) RETURN b.i AS i } RETURN z, i",
                "NULL, NULL",
            ),
            (
                "OPTIONAL MATCH (z:None) RETURN z.i, z IS NULL, EXISTS { MATCH (z)-[]->() }, COUNT(z), COUNT(*)",
                "NULL, TRUE, FALSE, 0, 1",
            ),
            (
                "MATCH (a:A) OPTIONAL MATCH (a)-[e]->(b) OPTIONAL MATCH (b)-[f]->(c) RETURN a.i, b.i, c.i",
                "1, 2, NULL; 2, NULL, NULL",
            ),
            (
                "MATCH (a:A) OPTIONAL { MATCH (a)-[e]->(b) MATCH (b)-[f]->(c) } RETURN a.i, b.i, c.i",
                "1, NULL, NULL; 2, NULL, NULL",
            ),
            (
                "MATCH (a:A) OPTIONAL MATCH (a)-[e]->(b) RETURN a.i, COUNT(b) AS c, COUNT(*) AS d",
                "1, 1, 1; 2, 0, 1",
            ),
            (
                "MATCH (a:A) OPTIONAL MATCH (a)-[e]->(b) WHERE b.i > 5 RETURN a.i, b",
                "1, NULL; 2, NULL",
            ),
            (
                "FOR x IN [1, 2, 3] RETURN VALUE { FOR y IN [1, 2, 3] FILTER y <= x RETURN COUNT(DISTINCT y) } AS c",
                "1; 2; 3",
            ),
            (
                "FOR x IN [1, 2, 3] RETURN VALUE { FOR y IN [1, 3, 2] FILTER y <= x RETURN y ORDER BY y DESC LIMIT 1 } AS c",
                "1; 2; 3",
            ),
            (
                "FOR x IN [1, 2] RETURN VALUE { RETURN VALUE { RETURN x * 10 } + x } AS v",
                "11; 22",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { RETURN x AS y UNION RETURN x * 10 AS y } RETURN y",
                "1; 10; 2; 20",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { FOR y IN [1, 2, 3] RETURN y EXCEPT RETURN x AS y } RETURN x, y",
                "1, 2; 1, 3; 2, 1; 2, 3",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { FOR y IN [1, 1, 2, 2] RETURN y EXCEPT ALL RETURN x AS y } RETURN x, y",
                "1, 1; 1, 2; 1, 2; 2, 1; 2, 1; 2, 2",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { VALUE c = x * 2 RETURN VALUE { RETURN c + 1 } AS y } RETURN y",
                "3; 5",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { VALUE c = x * 2 FOR z IN [1, 2] RETURN VALUE { RETURN c + z } AS y } RETURN x, y",
                "1, 3; 1, 4; 2, 5; 2, 6",
            ),
            (
                "FOR x IN [1, 2] RETURN VALUE { VALUE c = x * 3 RETURN VALUE { RETURN c } } AS y",
                "3; 6",
            ),
            (
                "FOR x IN [1, 2] RETURN x NEXT { VALUE c = 5 RETURN c + x AS y } UNION ALL RETURN VALUE { RETURN x } AS y",
                "1; 2; 6; 7",
            ),
            (
                "FOR x IN [[5], [6, 7]] CALL (x) { FOR y IN x WITH OFFSET o RETURN y, o } RETURN y, o",
                "5, 0; 6, 0; 7, 1",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { FOR y IN [2] FILTER y = x RETURN SUM(y) AS s } RETURN x, s",
                "1, NULL; 2, 2",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { FOR y IN [2, 2, 1] FILTER y = x RETURN DISTINCT y } RETURN x, y",
                "1, 1; 2, 2",
            ),
            (
                "FOR x IN [1, 2, 3] FILTER EXISTS { FOR y IN [2, 3, 4] FILTER y = x RETURN y } RETURN x",
                "2; 3",
            ),
            (
                "FOR x IN [1, 2] RETURN EXISTS { FOR y IN [1, 2, 3] RETURN y OFFSET 2 } AS a, EXISTS { FOR y IN [1, 2] RETURN y OFFSET 2 } AS b",
                "TRUE, FALSE; TRUE, FALSE",
            ),
            (
                "FOR x IN [1, 2] CALL (x) { INSERT (:N {i: x}) } RETURN x ;; MATCH (n:N) RETURN SUM(n.i), COUNT(*)",
                "3, 2",
            ),
            (
                "MATCH (a:A) SET a.i = VALUE { MATCH (b:A) RETURN SUM(b.i) } RETURN a.i",
                "3; 3",
            ),
            (
                "MATCH (a:A) SET a.i = a.i + 1 RETURN VALUE { MATCH (b:A) RETURN SUM(b.i) } AS s",
                "5; 5",
            ),
            (
                "MATCH (a:A) RETURN VALUE { MATCH (b:A) WHERE b.i > 1 RETURN COUNT(*) } AS s, a.i NEXT INSERT (:A {i: 7}) RETURN VALUE { MATCH (b:A) WHERE b.i > 1 RETURN COUNT(*) } AS s",
                "3; 3",
            ),
            (
                "FOR x IN [2, 1] CALL (x) { MATCH (a:A) RETURN a.i AS i ORDER BY i LIMIT 1 } RETURN x, i",
                "1, 1; 2, 1",
            ),
            (
                "FOR t IN TABLE { FOR x IN [2, 1] RETURN x ORDER BY x } RETURN t.x",
                ">1; 2",
            ),
            (
                "FOR k IN [1, 2] FOR t IN TABLE { FOR x IN [2, 1] FILTER x >= k RETURN x } RETURN k, t.x",
                "1, 1; 1, 2; 2, 2",
            ),
        ],
    );
}

#[test]
fn projections_over_pages_groups_and_nulls() {
    let (_d, e) = db();
    two_graphs(&e);
    check(
        &e,
        &[
            (
                "FOR x IN [1, 1, 2, 3, 3, 3] RETURN x, COUNT(*) AS c GROUP BY x ORDER BY c DESC, x OFFSET 1 LIMIT 1 NEXT RETURN x + c",
                "3",
            ),
            (
                "FOR x IN [1, 1, 2, 3, 3, 3] RETURN x, COUNT(*) AS c GROUP BY x ORDER BY c DESC LIMIT 2 NEXT RETURN SUM(x), SUM(c)",
                "4, 5",
            ),
            (
                "FOR x IN [1, 2] RETURN x ORDER BY x DESC LIMIT 1 NEXT MATCH (a:A {i: x}) RETURN a.i",
                "2",
            ),
            (
                "FOR x IN [1, 2] RETURN x ORDER BY x DESC LIMIT 1 NEXT OPTIONAL MATCH (a:A {i: x + 5}) RETURN x, a",
                "2, NULL",
            ),
            ("MATCH (a:A {i: NULL}) RETURN COUNT(*)", "0"),
            (
                "FOR x IN [NULL, 1] MATCH (a:A {i: x}) RETURN a.i, x",
                "1, 1",
            ),
            (
                "FOR x IN [NULL, 1] OPTIONAL MATCH (a:A {i: x}) RETURN a.i, x",
                "1, 1; NULL, NULL",
            ),
            (
                "MATCH (a:A) RETURN DISTINCT a.i > 0 AS p, COUNT(*) AS c",
                "TRUE, 2",
            ),
            ("MATCH (a:A) RETURN DISTINCT a.none AS p", "NULL"),
            (
                "MATCH (a)-[e:E]->{1,1}(b) RETURN COUNT(e.w), SUM(DISTINCT e.w)",
                "1, 10",
            ),
            (
                "MATCH (a:A), (b:A) RETURN COUNT(DISTINCT a.i + b.i), COUNT(*), SUM(DISTINCT a.i * b.i)",
                "3, 4, 7",
            ),
            (
                "MATCH (a:A), (b:A) RETURN a.i, SUM(b.i) AS s, COUNT(DISTINCT b) AS d GROUP BY a",
                "1, 3, 2; 2, 3, 2",
            ),
            (
                "FOR x IN [1, 2, 3] LET y = CASE WHEN x < 3 THEN NULL ELSE x END RETURN y IS NULL AS n, COUNT(y) AS c, COUNT(*) AS d",
                "FALSE, 1, 1; TRUE, 0, 2",
            ),
            (
                "FOR x IN [1, 2, 3, 4] RETURN MOD(x, 2) AS m, x > 2 AS b, SUM(x) AS s GROUP BY m, b",
                "0, FALSE, 2; 0, TRUE, 4; 1, FALSE, 1; 1, TRUE, 3",
            ),
            (
                "FOR x IN ['a', 'A', 'a '] RETURN COUNT(DISTINCT x), MIN(x), MAX(x)",
                "3, 'A', 'a '",
            ),
            (
                "FOR x IN [1, 'a', TRUE, 2.5] RETURN COUNT(DISTINCT x), COUNT(x)",
                "4, 4",
            ),
            (
                "FOR x IN [2, 0E0 / 0E0, 1E0 / 0E0] RETURN x > 0 AS p ORDER BY x",
                ">TRUE; TRUE; FALSE",
            ),
            (
                "FOR x IN [2, 0E0 / 0E0, NULL, 1] RETURN x = 2 AS p ORDER BY x DESC",
                ">NULL; FALSE; TRUE; FALSE",
            ),
            (
                "FOR x IN [9223372036854775807, 1] RETURN SUM(x) = 9223372036854775808, AVG(x) = 4611686018427387904",
                "TRUE, TRUE",
            ),
            (
                "FOR x IN [0.1, 0.2] RETURN SUM(x) = 0.3, AVG(x) = 0.15",
                "TRUE, TRUE",
            ),
            (
                "FOR x IN [1, 2] FOR y IN [x, x * 10] RETURN SUM(y), COUNT(DISTINCT x)",
                "33, 2",
            ),
            (
                "FOR x IN [1, 2] RETURN x AS a, x AS b NEXT RETURN SUM(a) AS b, SUM(b) AS a",
                "3, 3",
            ),
            (
                "FOR x IN [1, 2] RETURN x AS a, x * 10 AS b NEXT YIELD b, a RETURN a AS b, b AS a",
                "1, 10; 2, 20",
            ),
            (
                "FOR x IN [1, 2] RETURN x AS a, x * 10 AS b NEXT YIELD a AS b, b AS a RETURN a, b",
                "10, 1; 20, 2",
            ),
            (
                "FOR x IN [3, 1, 2] CALL (x) { RETURN x * x AS q ORDER BY q LIMIT 1 } RETURN q ORDER BY q LIMIT 2",
                ">1; 4",
            ),
            (
                "MATCH (a:A) RETURN a.i AS i ORDER BY EXISTS { MATCH (a)-[]->() }, i DESC",
                ">2; 1",
            ),
            (
                "MATCH (a:A) FILTER NOT EXISTS { MATCH (a)-[]->() } RETURN a.i",
                "2",
            ),
            (
                "MATCH (a:A) FILTER NOT EXISTS { MATCH (a)-[e]->(b) WHERE b.i = 9 } RETURN COUNT(*)",
                "2",
            ),
            (
                "MATCH (a:A) RETURN COALESCE(VALUE { MATCH (a)-[e]->(b) RETURN b.i }, -a.i) AS v",
                "-2; 2",
            ),
            (
                "MATCH (a:A) RETURN VALUE { MATCH (a)-[e]->(b) RETURN COUNT(*) } AS c, COUNT(*) AS n",
                "0, 1; 1, 1",
            ),
            (
                "MATCH (a:A) LET n = VALUE { MATCH (a)-[e]->(b) RETURN COUNT(*) } RETURN n, SUM(a.i) AS s GROUP BY n",
                "0, 2; 1, 1",
            ),
            (
                "FOR x IN [1, 2, 3] RETURN SUM(x) AS s, SUM(VALUE { FOR y IN [1, 2] FILTER y < x RETURN COUNT(*) }) AS t",
                "6, 3",
            ),
        ],
    );
}

/// The values of a property, as expressions: the types of the sprint, and
/// values that are equal, or nearly, in other types.
const VALUES: &[&str] = &[
    "-1",
    "0",
    "-0E0",
    "0.00",
    "1",
    "1.0",
    "1E0",
    "0.1",
    "0.1E0",
    "0.10000000000000000001",
    "9007199254740992",
    "9007199254740993",
    "9007199254740992E0",
    "9007199254740993.0",
    "9223372036854775807",
    "9223372036854775808",
    "9223372036854775808E0",
    "170141183460469231731687303715884105727",
    "99999999999999999999999999999999999999",
    "-99999999999999999999999999999999999999",
    "1E300",
    "1E0 / 0E0",
    "-1E0 / 0E0",
    "0E0 / 0E0",
    "''",
    "'a'",
    "'a\\u0000'",
    "'ab'",
    "'b'",
    "X''",
    "X'00'",
    "X'0000'",
    "X'01'",
    "X'61'",
    "TRUE",
    "FALSE",
    "[]",
    "[1]",
    "[1.0]",
    "[1, 2]",
    "[2]",
    "['a']",
    "['a', 'b']",
    "[X'61']",
    "DATE '2024-01-01'",
    "DATE '2024-01-02'",
    "TIMESTAMP '2024-01-01T00:00:00'",
    "ZONED_DATETIME('2024-01-01T12:00:00+01:00')",
    "ZONED_DATETIME('2024-01-01T11:00:00+00:00')",
    "ZONED_DATETIME('2024-01-01T11:00:00Z[Europe/London]')",
    "ZONED_DATETIME('2024-01-01T13:00:00+01:00')",
    "ZONED_TIME('12:00:00+01:00')",
    "ZONED_TIME('11:00:00+00:00')",
    "ZONED_TIME('01:00:00+02:00')",
    "TIME '12:00:00'",
    "TIME '11:59:59.999999999'",
    "DURATION 'P1D'",
    "DURATION 'PT24H'",
    "DURATION 'P1M'",
    "DURATION 'P30D'",
    "DURATION 'P1Y'",
    "DURATION 'P12M'",
    "[DURATION 'P1D']",
    "[DATE '2024-01-01']",
    "[0E0 / 0E0]",
    "[-0E0]",
    "[0]",
];

/// `:I`, with an index on `v` and one on `(u, v)`, and `:S`, without, hold the
/// same values: a third of them written by the transaction that reads.
#[test]
fn a_seek_gives_the_rows_of_a_scan() {
    let (_d, e) = db();
    let insert = |own: bool| {
        let nodes: Vec<String> = VALUES
            .iter()
            .enumerate()
            .filter(|(k, _)| (k % 3 == 0) == own)
            .flat_map(|(k, v)| {
                ["I", "S", "J"].map(|l| format!("(:{l} {{k: {k}, u: {}, v: {v}}})", k % 2))
            })
            .collect();
        format!("INSERT {}", nodes.join(", "))
    };
    rows(&e, &insert(false));
    let token = |kind, name| e.token(kind, name).unwrap();
    let (u, v) = (
        token(TokenKind::PropertyKey, "u"),
        token(TokenKind::PropertyKey, "v"),
    );
    for (label, props) in [("I", vec![v]), ("J", vec![u, v])] {
        let l = token(TokenKind::Label, label);
        let ix = e
            .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &props)
            .unwrap();
        e.wait_index(ix).unwrap();
    }
    let own = insert(true);
    let mut wrong = Vec::new();
    let mut compare = |cond: String, given: &str, rows_of: &str| {
        let text = |l: &str| format!("{given} MATCH (b:{l}) WHERE {cond} {rows_of}");
        let of = |l: &str| {
            outcome(
                &e,
                &format!("{own} ;; {}", text(l)),
                &Params::new(),
                MEMORY,
                false,
            )
        };
        let want = of("S");
        for l in ["I", "J"] {
            // `J` is sought only with `u` in the condition.
            if l == "I" || cond.contains("b.u =") {
                assert!(
                    operators(&e, &text(l)).iter().any(|o| o.contains("Seek")),
                    "{}",
                    text(l)
                );
            }
            let got = of(l);
            if got != want {
                wrong.push(format!("{}\n  got  {got}\n  want {want}", text(l)));
            }
        }
        want
    };
    let each = "MATCH (a:S) RETURN a.k AS i, a.v AS x NEXT";
    let both = "MATCH (a:S), (c:S) RETURN a.k AS i, a.v AS x, c.k AS j, c.v AS y NEXT";
    let mut met = 0;
    for op in ["=", "<", "<=", ">", ">="] {
        for cond in [
            format!("b.v {op} x"),
            format!("x {op} b.v"),
            format!("b.u = 1 AND b.v {op} x"),
        ] {
            let want = compare(cond, each, "RETURN i, b.k");
            met += want.matches(';').count();
        }
        for (k, v) in VALUES.iter().enumerate() {
            compare(format!("b.v {op} {v}"), "", "RETURN b.k");
            if k % 4 == 0 {
                compare(format!("b.v {op} {v} AND b.u >= 0"), "", "RETURN b.k");
            }
        }
    }
    for (lo, hi) in [(">", "<"), (">=", "<="), (">", "<="), (">=", "<")] {
        compare(
            format!("b.v {lo} x AND b.v {hi} y"),
            both,
            "RETURN COUNT(*), SUM(i * 10000 + j * 100 + b.k), SUM(i * j * b.k)",
        );
    }
    assert!(met > 1_000, "{met} rows met");
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

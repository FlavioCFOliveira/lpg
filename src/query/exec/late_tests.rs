//! Tests of the graphs, graph types and schemas that a program names after a
//! catalog-modifying statement of its own (GP18; rmp #543): the statement
//! that names one sees the catalog as the statement before it left it.

use super::tests::support::{error, rows, rows_in, session};
use super::{Params, collect, explain, profile};
use crate::catalog::TokenKind;
use crate::index::{Entity, SchemaKind};
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

fn int(i: i64) -> Value {
    Value::Int(i)
}

/// A program reads and writes a graph that it created itself, by every way
/// of naming it.
#[test]
fn a_program_uses_the_graph_it_creates() {
    let (_d, e) = db();
    for (i, use_it) in ["USE /public/g", "USE g", "USE /public/`g`"]
        .into_iter()
        .enumerate()
    {
        let text = format!(
            "CREATE GRAPH /public/g ANY \
             NEXT {use_it} INSERT (:A {{k: 1}})-[:R]->(:A {{k: 2}}) \
             NEXT {use_it} MATCH (a:A)-[:R]->(b:A) RETURN a.k AS x, b.k AS y, a"
        );
        let r = rows(&e, &text);
        assert_eq!(r.len(), 1, "{text}");
        assert_eq!(r[0][..2], [int(1), int(2)], "{text}");
        let q = "USE /public/g MATCH (n) RETURN COUNT(*) AS n";
        assert_eq!(rows(&e, q), vec![vec![int(2)]], "{i}");
        rows(&e, "DROP GRAPH /public/g");
    }
    // The session's graph has none of it.
    let q = "MATCH (n) RETURN COUNT(*) AS n";
    assert_eq!(rows(&e, q), vec![vec![int(0)]]);
}

/// The schema, the graph type and the graph of one program; the copy of the
/// session's graph as the statement before left it.
#[test]
fn a_program_uses_the_schema_and_the_type_it_creates() {
    let (_d, e) = db();
    let define = "CREATE SCHEMA /s \
         CREATE GRAPH TYPE /s/t { (P :P {k INT}) } \
         CREATE GRAPH /s/g TYPED /s/t";
    // The type holds for what the same program writes.
    let err = error(&e, &format!("{define} NEXT USE /s/g INSERT (:Q)"));
    assert_eq!(err.code(), "G2000", "{err}");
    let err = error(&e, "DROP SCHEMA /s");
    assert_eq!(
        err.code(),
        "42000",
        "the failed program left nothing: {err}"
    );
    let q = format!(
        "{define} NEXT USE /s/g INSERT (:P {{k: 7}}) \
         NEXT CALL {{ AT /s USE g MATCH (p:P) RETURN p.k AS k }} RETURN k"
    );
    assert_eq!(rows(&e, &q), vec![vec![int(7)]]);
    let q = "INSERT (:L), (:L) \
         NEXT CREATE GRAPH /public/twin ANY AS COPY OF CURRENT_GRAPH \
         NEXT USE /public/twin MATCH (l:L) RETURN COUNT(*) AS n";
    assert_eq!(rows(&e, q), vec![vec![int(2)]]);
}

/// A graph as a value, and as the source of another one.
#[test]
fn a_created_graph_is_a_value() {
    let (_d, e) = db();
    let q = "CREATE GRAPH /public/g ANY \
         NEXT USE /public/g INSERT (:A) \
         NEXT RETURN GRAPH /public/g AS g \
         NEXT RETURN g IS NOT NULL AS there, g = GRAPH /public/g AS equal";
    let there = Value::Bool(true);
    assert_eq!(rows(&e, q), vec![vec![there.clone(), there]]);
    // Not there at the end: no identifier of another object.
    let q = "DROP GRAPH /public/g NEXT RETURN GRAPH /public/g AS g";
    assert_eq!(error(&e, q).code(), "42002");
}

/// A pattern of a graph that the program created joins with a value where it
/// is an element of that graph (rmp #605).
#[test]
fn a_pattern_of_a_created_graph_joins_with_a_value() {
    let (_d, e) = db();
    let q = "INSERT (h:Home) RETURN h \
         NEXT CREATE GRAPH /public/g ANY \
         NEXT USE /public/g INSERT (n:A) \
         NEXT USE /public/g MATCH (n:A) RETURN n \
         NEXT MATCH (h:Home) RETURN n, h \
         NEXT FOR x IN [n, h] RETURN x \
         NEXT USE /public/g MATCH (x) RETURN COUNT(*) AS n";
    assert_eq!(rows(&e, q), vec![vec![int(1)]]);
}

/// A statement never reads a graph that the program replaced or dropped,
/// and finds the one that is there.
#[test]
fn a_replaced_or_dropped_graph_is_not_read() {
    let (_d, e) = db();
    rows(&e, "CREATE GRAPH /public/g ANY");
    rows(&e, "USE /public/g INSERT (:Old), (:Old)");
    let count = "USE /public/g MATCH (n) RETURN COUNT(*) AS n";
    let q = format!("CREATE GRAPH IF NOT EXISTS /public/g ANY NEXT {count}");
    assert_eq!(rows(&e, &q), vec![vec![int(2)]], "it is kept");
    let q = format!("{count} NEXT CREATE OR REPLACE GRAPH /public/g ANY NEXT {count}");
    assert_eq!(rows(&e, &q), vec![vec![int(0)]], "it is replaced");
    let q = format!("DROP GRAPH /public/g NEXT {count}");
    assert_eq!(error(&e, &q).code(), "42002");
    assert_eq!(rows(&e, count), vec![vec![int(0)]], "it is still there");
    // By its name before the change, and once per row: the second row would
    // read trees that the first one dropped.
    let q = "FOR i IN [1, 2] CALL (i) { \
             USE /public/g MATCH (n) RETURN COUNT(*) AS n \
             NEXT CREATE OR REPLACE GRAPH /public/g ANY NEXT RETURN 1 AS one } \
         RETURN one";
    assert_eq!(error(&e, q).code(), "22G11");
    // An element of a dropped graph is no element with NULL properties.
    rows(&e, "USE /public/g INSERT (:Old {k: 1})");
    let q = "USE /public/g MATCH (n:Old) CALL { DROP GRAPH /public/g } RETURN n.k AS k";
    assert_eq!(error(&e, q).code(), "22G11");
}

/// The elements of a graph live on when the program drops or replaces
/// another one.
#[test]
fn the_elements_of_another_graph_stay() {
    let (_d, e) = db();
    for drop in [
        "DROP GRAPH /public/a",
        "CREATE OR REPLACE GRAPH /public/a ANY",
    ] {
        for g in ["a", "b"] {
            rows(&e, &format!("CREATE OR REPLACE GRAPH /public/{g} ANY"));
            let q = format!("USE /public/{g} INSERT (:N {{k: 7}})-[:R {{w: 5}}]->(:M)");
            rows(&e, &q);
        }
        let start = format!("USE /public/a MATCH (n) RETURN COUNT(*) AS n NEXT {drop}");
        let q = format!("{start} NEXT USE /public/b MATCH (n:N) RETURN n");
        assert!(matches!(rows(&e, &q)[0][0], Value::Node(_)), "{drop}");
        rows(&e, "CREATE OR REPLACE GRAPH /public/a ANY");
        // SAME and the properties read, a missing one too, then writes.
        let q = format!(
            "{start} NEXT USE /public/b MATCH (n:N)-[r]->(m) \
             RETURN n.k AS k, n.none IS NULL AS no, r.w AS w, SAME(n, n) AS one_n, \
                    SAME(r, r) AS one_r, n IS SOURCE OF r AS source"
        );
        let yes = Value::Bool(true);
        let want = [int(7), yes.clone(), int(5), yes.clone(), yes.clone(), yes];
        assert_eq!(rows(&e, &q), vec![want.to_vec()], "{drop}");
        rows(&e, "CREATE OR REPLACE GRAPH /public/a ANY");
        let q = format!(
            "{start} NEXT USE /public/b MATCH (n:N) SET n.k = 8 INSERT (n)-[:S]->(:New {{k: 1}}) \
             NEXT USE /public/b MATCH (n:N)-[:S]->(x:New) RETURN n.k + x.k AS k"
        );
        assert_eq!(rows(&e, &q), vec![vec![int(9)]], "{drop}");
        // Elements held while the other graph goes, and those that go.
        rows(&e, "CREATE OR REPLACE GRAPH /public/a ANY");
        rows(&e, "USE /public/a INSERT (:N {k: 1})");
        let held = |g: &str, x: &str| {
            format!("USE /public/{g} MATCH (n:N) CALL {{ {drop} }} RETURN {x} AS x")
        };
        assert_eq!(rows(&e, &held("b", "n.k")), vec![vec![int(8)]], "{drop}");
        for x in ["n.k", "SAME(n, n)"] {
            rows(&e, "CREATE OR REPLACE GRAPH /public/a ANY");
            rows(&e, "USE /public/a INSERT (:N {k: 1})");
            assert_eq!(error(&e, &held("a", x)).code(), "22G11", "{drop}: {x}");
        }
    }
}

/// A statement of the block runs once, whatever the rows before it.
#[test]
fn a_catalog_statement_after_next_runs_once() {
    let (_d, e) = db();
    rows(&e, "INSERT (:L {k: 1}), (:L {k: 2})");
    for before in ["MATCH (l:L) RETURN l", "MATCH (l:None) RETURN l"] {
        let q = format!("{before} NEXT CREATE GRAPH /public/g ANY NEXT RETURN 1 AS one");
        assert_eq!(rows(&e, &q), vec![vec![int(1)]], "{before}");
        rows(&e, "DROP GRAPH /public/g");
    }
    // As does one after a call that gives several rows, or none.
    for body in ["MATCH (l:L) RETURN l", "MATCH (l:None) RETURN l"] {
        rows(
            &e,
            &format!("CREATE SCHEMA /s CALL {{ {body} }} CREATE GRAPH /s/g ANY"),
        );
        rows(&e, "DROP GRAPH /s/g DROP SCHEMA /s");
    }
    // The body of a call runs once per row, and sees the variables of it.
    let q = "MATCH (l:L) CALL (l) { \
             CREATE GRAPH IF NOT EXISTS /public/g ANY \
             NEXT RETURN 1 AS one } \
         RETURN SUM(l.k) AS k, SUM(one) AS n";
    assert_eq!(rows(&e, q), vec![vec![int(3), int(2)]]);
}

/// A graph made in the body of a call, once per row, is used by the rest of
/// the body and by what follows the call.
#[test]
fn the_body_of_a_call_uses_the_graph_it_creates() {
    let (_d, e) = db();
    let q = "FOR i IN [1, 2, 3] CALL { \
             CREATE OR REPLACE GRAPH /public/g ANY \
             NEXT USE /public/g INSERT (:A) \
             NEXT USE /public/g MATCH (a:A) RETURN COUNT(*) AS n } \
         RETURN SUM(n) AS n \
         NEXT YIELD n USE /public/g MATCH (a:A) RETURN n, COUNT(*) AS last GROUP BY n";
    assert_eq!(rows(&e, q), vec![vec![int(3), int(1)]]);
}

/// A failure after the graph was made and written undoes both.
#[test]
fn a_failure_undoes_the_graph_and_its_data() {
    let (_d, e) = db();
    let q = "INSERT (:Here) NEXT CREATE GRAPH /public/g ANY \
         NEXT USE /public/g INSERT (:A) NEXT RETURN 1 / 0 AS x";
    assert_eq!(error(&e, q).code(), "22012");
    assert_eq!(error(&e, "DROP GRAPH /public/g").code(), "42000");
    let q = "MATCH (n) RETURN COUNT(*) AS n";
    assert_eq!(rows(&e, q), vec![vec![int(0)]]);
}

/// A plan of the cache serves the program again, for the graph that is
/// there then.
#[test]
fn a_cached_plan_opens_the_graph_of_its_own_run() {
    let (_d, e) = db();
    let q = "CREATE OR REPLACE GRAPH /public/g ANY \
         NEXT USE /public/g INSERT (:A) \
         NEXT USE /public/g MATCH (a:A) RETURN COUNT(*) AS n";
    for run in 0..4 {
        assert_eq!(rows(&e, q), vec![vec![int(1)]], "run {run}");
    }
}

/// The constraint and the indexes of a graph that the program keeps hold for
/// what the program writes into it, whose plan was made without them.
#[test]
fn the_schema_of_a_kept_graph_holds() {
    let (_d, e) = db();
    rows(&e, "CREATE GRAPH /public/g ANY");
    let id = {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        tx.resolve(&["public", "g"]).unwrap().unwrap().id
    };
    let u = e.token(TokenKind::Label, "U").unwrap();
    let v = e.token(TokenKind::PropertyKey, "v").unwrap();
    e.create_constraint(id, SchemaKind::Unique, Entity::Node, u, &[v])
        .unwrap();
    let keep = "CREATE GRAPH IF NOT EXISTS /public/g ANY NEXT USE /public/g";
    rows(&e, &format!("{keep} INSERT (:U {{v: 1}})"));
    let plain = error(&e, "USE /public/g INSERT (:U {v: 1})");
    let late = error(&e, &format!("{keep} INSERT (:U {{v: 1}})"));
    assert_eq!(late.code(), plain.code(), "{late}");
    rows(&e, &format!("{keep} MATCH (u:U) SET u.v = 2"));
    // By the index of the constraint, and without it.
    for (value, n) in [(1, 0), (2, 1)] {
        let q = format!("MATCH (u:U {{v: {value}}}) RETURN COUNT(*) AS n");
        let by_index = rows(&e, &format!("USE /public/g {q}"));
        assert_eq!(by_index, vec![vec![int(n)]], "{value}");
        assert_eq!(rows(&e, &format!("{keep} {q}")), by_index, "{value}");
    }
}

/// EXPLAIN creates nothing; PROFILE runs the program.
#[test]
fn explain_and_profile_of_a_late_graph() {
    let (_d, e) = db();
    let q = "CREATE GRAPH /public/g ANY NEXT USE /public/g MATCH (n) RETURN COUNT(*) AS n";
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    explain(q, &mut tx, &session(), &Params::new()).unwrap();
    tx.commit().unwrap();
    assert_eq!(error(&e, "DROP GRAPH /public/g").code(), "42000");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = profile(q, &mut tx, &session(), &Params::new()).unwrap();
    assert_eq!(collect(&mut c, &mut tx).unwrap(), vec![vec![int(0)]]);
    tx.commit().unwrap();
    rows(&e, "DROP GRAPH /public/g");
}

/// A name that no statement of the program changes is resolved before it
/// runs, and so is a schema that it drops.
#[test]
fn an_unknown_name_is_still_refused() {
    let (_d, e) = db();
    for text in [
        "CREATE GRAPH /public/g ANY NEXT USE /public/h MATCH (n) RETURN n",
        "CREATE GRAPH TYPE /public/t { (:A) } NEXT USE /public/t MATCH (n) RETURN n",
        "CREATE SCHEMA /s NEXT USE /s/g MATCH (n) RETURN n",
    ] {
        assert_eq!(error(&e, text).code(), "42002", "{text}");
    }
}

lpg_test! {
    /// A program that creates a graph and fills it gives what the same
    /// statements give one at a time in one transaction.
    fn one_program_is_its_statements_in_order(ctx) {
        use rand::RngExt;
        let (_d, e) = db();
        for round in 0..ctx.at_least(20) {
            let rng = ctx.rng();
            let n = rng.random_range(1..5_i64);
            let k = rng.random_range(0..5_i64);
            let create = ["CREATE GRAPH", "CREATE OR REPLACE GRAPH", "CREATE GRAPH IF NOT EXISTS"]
                [rng.random_range(0..3)];
            let g = format!("/public/g{}", rng.random_range(0..3));
            let steps = [
                format!("{create} {g} ANY"),
                format!("USE {g} FOR i IN {:?} INSERT (:A {{k: i + {k}}})", (0..n).collect::<Vec<_>>()),
                format!("USE {g} MATCH (a:A) RETURN COUNT(*) AS n, SUM(a.k) AS k"),
            ];
            // One run in a transaction that is rolled back, then the other.
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let apart: Result<Vec<_>, _> = steps
                .iter()
                .map(|s| rows_in(&mut tx, s, &Params::new()))
                .collect();
            tx.abort();
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let one = rows_in(&mut tx, &steps.join(" NEXT "), &Params::new());
            match (apart, one) {
                (Ok(mut a), Ok(b)) => {
                    assert_eq!(a.pop(), Some(b), "round {round}: {steps:?}");
                    tx.commit().unwrap();
                }
                (Err(a), Err(b)) => assert_eq!(a.code(), b.code(), "round {round}: {steps:?}"),
                (a, b) => panic!("round {round}: {steps:?}: {a:?}, {b:?}"),
            }
        }
    }
}

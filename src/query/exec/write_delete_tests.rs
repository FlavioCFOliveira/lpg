//! Tests of `DELETE` (rmp #194, GD04; GD03 with rmp #198) and of label
//! `SET` and `REMOVE` (rmp #195, GD02): their results, counters and
//! GQLSTATUS codes, snapshot visibility, conflicts (TS-15), crash
//! recovery, garbage collection, indexes and constraints.

use super::tests::support::{error, rows, rows_in};
use rand::RngExt;

use super::{Params, collect, explain, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::error::Error;
use crate::index::{Entity, SchemaKind};
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::tests::{db, pause_gc, reopen};
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

use super::tests::support::session;

/// The rows of `text` in a transaction of its own, committed, with the
/// statement's write counters.
fn counted(e: &Engine, text: &str) -> (Vec<Vec<Value>>, super::Counters) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
    let r = collect(&mut c, &mut tx).unwrap_or_else(|err| panic!("{text}: {err}"));
    let n = c.counters();
    tx.commit().unwrap();
    (r, n)
}

fn int(i: i64) -> Value {
    Value::Int(i)
}

/// The single integer of `text`'s single row.
fn one(e: &Engine, text: &str) -> i64 {
    match rows(e, text).as_slice() {
        [r] => match r.as_slice() {
            [Value::Int(i)] => *i,
            other => panic!("{text}: {other:?}"),
        },
        other => panic!("{text}: {other:?}"),
    }
}

fn integrity(e: &Engine) {
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{p:?}");
}

/// The operator names of `text`'s plan.
fn plan_names(e: &Engine, text: &str) -> Vec<String> {
    fn walk(d: &crate::query::plan::Description, out: &mut Vec<String>) {
        out.push(d.name.clone());
        d.children.iter().for_each(|c| walk(c, out));
    }
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let d = explain(text, &mut tx, &session(), &Params::new()).unwrap();
    tx.abort();
    let mut out = Vec::new();
    walk(&d, &mut out);
    out
}

/// rmp #194 AC 1 and 2: an isolated node is deleted; a node with an edge
/// fails with G1001 and changes nothing; `DETACH DELETE` deletes the node
/// and its edges; deleting an edge leaves both endpoints. The counters
/// count what was deleted; `NODETACH` is the default.
#[test]
fn delete_nodes_and_edges() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:L {k: 1}), (a:L {k: 2})-[:R]->(b:M {k: 3}), (a)-[:R]->(c:M {k: 4})",
    );
    let (_, n) = counted(&e, "MATCH (n:L {k: 1}) DELETE n");
    assert_eq!((n.nodes_deleted, n.edges_deleted), (1, 0));
    assert_eq!(one(&e, "MATCH (n:L {k: 1}) RETURN count(n) AS c"), 0);
    for text in [
        "MATCH (n:L {k: 2}) DELETE n",
        "MATCH (n:L {k: 2}) NODETACH DELETE n",
    ] {
        assert_eq!(error(&e, text).code(), "G1001", "{text}");
    }
    assert_eq!(one(&e, "MATCH (n) RETURN count(n) AS c"), 3);
    assert_eq!(one(&e, "MATCH ()-[r]->() RETURN count(r) AS c"), 2);
    // An edge: both endpoints stay.
    let (_, n) = counted(&e, "MATCH (:L {k: 2})-[r:R]->(:M {k: 3}) DELETE r");
    assert_eq!((n.nodes_deleted, n.edges_deleted), (0, 1));
    assert_eq!(
        rows(&e, "MATCH (n) RETURN n.k AS k ORDER BY k"),
        vec![vec![int(2)], vec![int(3)], vec![int(4)]]
    );
    // DETACH DELETE: the node and its remaining edge.
    let (_, n) = counted(&e, "MATCH (n:L {k: 2}) DETACH DELETE n");
    assert_eq!((n.nodes_deleted, n.edges_deleted), (1, 1));
    assert_eq!(one(&e, "MATCH ()-[r]->() RETURN count(r) AS c"), 0);
    assert_eq!(
        rows(&e, "MATCH (n) RETURN n.k AS k ORDER BY k"),
        vec![vec![int(3)], vec![int(4)]]
    );
    integrity(&e);
}

/// rmp #194 (DECISION 1585): the nodes of a statement are deleted after
/// its last row, so a node whose edge another row deletes is deleted
/// (openCypher TCK `Delete4.feature` [1]); NULL items are ignored; a node
/// deleted twice counts once; a path deletes its elements; other values
/// fail with 22G03; reading a deleted element fails with 22G11; an edge
/// to a node the statement deleted fails with G1002.
#[test]
fn delete_items_and_deleted_referents() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A {k: 1})-[:R]->(:B {k: 2})");
    let (r, n) = counted(&e, "MATCH (a)-[r]-(b) DELETE r, a, b RETURN count(*) AS c");
    assert_eq!(r, vec![vec![int(2)]]);
    assert_eq!((n.nodes_deleted, n.edges_deleted), (2, 1));
    assert_eq!(one(&e, "MATCH (n) RETURN count(n) AS c"), 0);

    rows(&e, "INSERT (:P {k: 1})-[:R]->(:P {k: 2})-[:R]->(:P {k: 3})");
    let (_, n) = counted(&e, "OPTIONAL MATCH (n:Nope) DELETE n");
    assert_eq!((n.nodes_deleted, n.edges_deleted), (0, 0));
    let (_, n) = counted(
        &e,
        "MATCH p = (:P {k: 1})-[:R]->(:P {k: 2})-[:R]->(:P {k: 3}) DELETE p",
    );
    assert_eq!((n.nodes_deleted, n.edges_deleted), (3, 2));
    integrity(&e);

    rows(&e, "INSERT (:Q {k: 1, v: 'x'}), (:Q {k: 2})");
    assert_eq!(error(&e, "MATCH (n:Q) DELETE n.k").code(), "22G03");
    // A constant is refused before any row (openCypher `Delete5` [9]).
    assert_eq!(error(&e, "MATCH (n:Nope) DELETE 1 + 1").code(), "22G03");
    assert_eq!(
        error(&e, "MATCH (n:Q {k: 1}) DELETE n RETURN n.v AS v").code(),
        "22G11"
    );
    assert_eq!(
        error(&e, "MATCH (n:Q {k: 1}) DELETE n SET n.v = 'y'").code(),
        "22G11"
    );
    assert_eq!(
        error(
            &e,
            "MATCH (a:Q {k: 1}), (b:Q {k: 2}) DETACH DELETE a INSERT (a)-[:R]->(b)"
        )
        .code(),
        "G1002"
    );
    // Each failed statement changed nothing.
    assert_eq!(one(&e, "MATCH (n:Q) RETURN count(n) AS c"), 2);
    // Double delete of one node counts once.
    let (_, n) = counted(&e, "MATCH (a:Q), (b:Q) DELETE a, b");
    assert_eq!(n.nodes_deleted, 2);
    integrity(&e);
}

/// rmp #208: an edge whose endpoint node belongs to another graph fails
/// with G1003 "endpoint node not in current working graph" (ISO/IEC 39075
/// conditions insert; gql-compat
/// `condition/g1003/edge-to-a-node-from-another-graph`), in a statement
/// block and within one statement's `USE`; an endpoint that no graph
/// holds keeps 50N00 (`Missing::EndpointNode`).
#[test]
fn an_endpoint_of_another_graph_fails_with_g1003() {
    let (_d, e) = db();
    rows(&e, "CREATE PROPERTY GRAPH a ANY");
    rows(&e, "CREATE PROPERTY GRAPH b ANY");
    rows(&e, "USE a INSERT (:P {n: 1})");
    rows(&e, "USE b INSERT (:P {n: 2})");
    let text = "USE a MATCH (x:P) RETURN x NEXT USE b MATCH (y:P) INSERT (x)-[:K]->(y)";
    assert_eq!(error(&e, text).code(), "G1003");
    // The node of graph `a` as the source, the target, or both.
    let text = "USE a MATCH (x:P) RETURN x NEXT USE b MATCH (y:P) INSERT (y)-[:K]->(x)";
    assert_eq!(error(&e, text).code(), "G1003");
    // The failed statements inserted nothing.
    assert_eq!(one(&e, "USE b MATCH ()-[k]->() RETURN count(k) AS c"), 0);
    // A node that no graph holds: still 50N00.
    let ty = e.token(TokenKind::EdgeType, "K").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let n = tx.create_node(&g, &[], &[]).unwrap();
    let err = tx.create_edge(&g, n, u64::MAX >> 8, ty, &[]).unwrap_err();
    assert!(
        matches!(
            err,
            crate::storage::error::Error::NotFound(crate::storage::error::Missing::EndpointNode)
        ),
        "{err}"
    );
    assert_eq!(err.gqlstatus().code(), "50N00");
}

/// rmp #194 AC 3: a delete is invisible to a snapshot taken before its
/// commit; a serializable transaction that inserts an edge to a node
/// deleted after its snapshot fails with 25N11; a node deleter whose
/// snapshot misses an edge committed later fails with 25N11 (TS-15).
#[test]
fn deletes_respect_snapshots_and_conflict() {
    let (_d, e) = db();
    rows(&e, "INSERT (:L {k: 1}), (:L {k: 2}), (:L {k: 3})");
    let mut old = e.begin(Isolation::Snapshot).unwrap();
    // Taken before the delete commits: it pins the snapshot.
    assert_eq!(
        rows_in(&mut old, "MATCH (n:L) RETURN count(n) AS c", &Params::new()).unwrap(),
        vec![vec![int(3)]]
    );
    rows(&e, "MATCH (n:L {k: 1}) DELETE n");
    assert_eq!(
        rows_in(
            &mut old,
            "MATCH (n:L) RETURN n.k AS k ORDER BY k",
            &Params::new()
        )
        .unwrap(),
        vec![vec![int(1)], vec![int(2)], vec![int(3)]]
    );
    old.abort();
    assert_eq!(one(&e, "MATCH (n:L) RETURN count(n) AS c"), 2);

    // An edge to a node deleted after the inserter's snapshot.
    let mut ins = e.begin(Isolation::Serializable).unwrap();
    rows_in(&mut ins, "MATCH (n:L) RETURN count(n) AS c", &Params::new()).unwrap();
    rows(&e, "MATCH (n:L {k: 2}) DELETE n");
    // The inserter's snapshot still sees node 2. An edge between live
    // nodes needs no conflict; an edge to the deleted node fails.
    rows_in(
        &mut ins,
        "MATCH (a:L {k: 3}) INSERT (a)-[:R]->(:M)",
        &Params::new(),
    )
    .unwrap();
    let r = rows_in(
        &mut ins,
        "MATCH (a:L {k: 2}), (b:L {k: 3}) INSERT (a)-[:R]->(b)",
        &Params::new(),
    );
    assert_eq!(r.unwrap_err().code(), "25N11");
    assert_eq!(one(&e, "MATCH ()-[r]->() RETURN count(r) AS c"), 0);

    // A deleter whose snapshot misses an edge committed after it.
    rows(&e, "INSERT (:N {k: 1}), (:N {k: 2})");
    let mut del = e.begin(Isolation::Serializable).unwrap();
    rows_in(&mut del, "MATCH (n:N) RETURN count(n) AS c", &Params::new()).unwrap();
    rows(&e, "MATCH (a:N {k: 1}), (b:N {k: 2}) INSERT (a)-[:R]->(b)");
    let r = rows_in(&mut del, "MATCH (n:N {k: 1}) DELETE n", &Params::new());
    assert_eq!(r.unwrap_err().code(), "25N11");
    assert_eq!(one(&e, "MATCH (n:N) RETURN count(n) AS c"), 2);
    integrity(&e);
}

/// rmp #194 AC 3: deletes survive crash recovery (the engine is dropped
/// without a close, so the WAL is replayed), the collector removes their
/// delete-stamped entries, and range and uniqueness indexes reflect them:
/// the deleted key is gone from the index seek and can be inserted again.
#[test]
fn deletes_survive_recovery_are_collected_and_leave_the_indexes() {
    let (d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let k = e.token(TokenKind::PropertyKey, "k").unwrap();
    let range = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[k])
        .unwrap();
    e.wait_index(range).unwrap();
    let m = e.token(TokenKind::Label, "M").unwrap();
    e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, m, &[k])
        .unwrap();
    rows(
        &e,
        "INSERT (:L&M {k: 1})-[:R]->(:L&M {k: 2}), (:L&M {k: 3}), (:L&M {k: 4})",
    );
    rows(&e, "MATCH (n:L {k: 1}) DETACH DELETE n");
    rows(&e, "MATCH (n:L {k: 3}) DELETE n");
    drop(e);
    let e = reopen(d.path());
    assert!(!e.recovered().clean, "the WAL was replayed");
    assert!(
        plan_names(&e, "MATCH (n:L {k: 1}) RETURN n")
            .iter()
            .any(|n| n.starts_with("NodeIndexSeek")),
        "an index seek"
    );
    for k in [1, 3] {
        assert_eq!(
            one(&e, &format!("MATCH (n:L {{k: {k}}}) RETURN count(n) AS c")),
            0
        );
    }
    assert_eq!(
        rows(&e, "MATCH (n:L) RETURN n.k AS k ORDER BY k"),
        vec![vec![int(2)], vec![int(4)]]
    );
    assert_eq!(one(&e, "MATCH ()-[r]->() RETURN count(r) AS c"), 0);
    integrity(&e);
    // The uniqueness constraint holds 2 and 4 only.
    rows(&e, "INSERT (:M {k: 1}), (:M {k: 3})");
    assert_eq!(error(&e, "INSERT (:M {k: 2})").code(), "22N79");
    // The collector removes the delete-stamped entries.
    pause_gc(&e);
    rows(&e, "MATCH (n:M {k: 4}) DELETE n");
    let p = crate::tx::gc::pass(e.core()).unwrap();
    assert!(p.removed > 0, "{} entries removed", p.removed);
    assert_eq!(one(&e, "MATCH (n:M) RETURN count(n) AS c"), 3);
    integrity(&e);
}

/// rmp #195 AC 1 and 2: `SET n:L` makes the node found by the label
/// scan and by an index on `L`; `REMOVE n:L` takes it out of both; the
/// `IS` spelling does the same; a present label added or an absent one
/// removed counts nothing; a uniqueness constraint on `L` fails at once
/// with 22N79 when `SET n:L` adds the label; an edge variable fails with
/// 42000 when bound.
#[test]
fn label_set_and_remove() {
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let k = e.token(TokenKind::PropertyKey, "k").unwrap();
    let ix = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[k])
        .unwrap();
    e.wait_index(ix).unwrap();
    rows(
        &e,
        "INSERT (:A {k: 1}), (:A {k: 2}), (:A {k: 3})-[:R]->(:A {k: 4})",
    );
    let (_, n) = counted(&e, "MATCH (n:A) WHERE n.k <= 2 SET n:L");
    assert_eq!(n.labels_added, 2);
    let (_, n) = counted(&e, "MATCH (n:A {k: 3}) SET n IS L");
    assert_eq!(n.labels_added, 1);
    let (_, n) = counted(&e, "MATCH (n:A {k: 3}) SET n:L");
    assert_eq!(n.labels_added, 0, "already present");
    assert_eq!(
        rows(&e, "MATCH (n:L) RETURN n.k AS k ORDER BY k"),
        vec![vec![int(1)], vec![int(2)], vec![int(3)]]
    );
    assert_eq!(one(&e, "MATCH (n:L {k: 2}) RETURN n.k AS k"), 2);
    // The two reads go through the index and the label scan.
    assert!(
        plan_names(&e, "MATCH (n:L {k: 2}) RETURN n.k AS k")
            .iter()
            .any(|n| n.starts_with("NodeIndexSeek")),
        "{:?}",
        plan_names(&e, "MATCH (n:L {k: 2}) RETURN n.k AS k")
    );
    assert!(
        plan_names(&e, "MATCH (n:L) RETURN n.k AS k")
            .iter()
            .any(|n| n == "NodeByLabelScan")
    );
    let (_, n) = counted(&e, "MATCH (n:L {k: 2}) REMOVE n:L");
    assert_eq!(n.labels_removed, 1);
    let (_, n) = counted(&e, "MATCH (n:L {k: 1}) REMOVE n IS L");
    assert_eq!(n.labels_removed, 1);
    let (_, n) = counted(&e, "MATCH (n:A {k: 4}) REMOVE n:L");
    assert_eq!(n.labels_removed, 0, "absent");
    assert_eq!(
        rows(&e, "MATCH (n:L) RETURN n.k AS k ORDER BY k"),
        vec![vec![int(3)]]
    );
    for k in [1, 2] {
        assert_eq!(
            one(&e, &format!("MATCH (n:L {{k: {k}}}) RETURN count(n) AS c")),
            0
        );
    }
    // The labels other than L are kept.
    assert_eq!(one(&e, "MATCH (n:A) RETURN count(n) AS c"), 4);
    integrity(&e);

    // Uniqueness on U: adding U to a node whose value is used fails.
    let u = e.token(TokenKind::Label, "U").unwrap();
    e.create_constraint(DEFAULT_GRAPH_ID, SchemaKind::Unique, Entity::Node, u, &[k])
        .unwrap();
    rows(&e, "INSERT (:U {k: 1})");
    assert_eq!(error(&e, "MATCH (n:A {k: 1}) SET n:U").code(), "22N79");
    rows(&e, "MATCH (n:A {k: 2}) SET n:U");
    assert_eq!(one(&e, "MATCH (n:U) RETURN count(n) AS c"), 2);
    // An edge has one immutable type.
    assert_eq!(error(&e, "MATCH ()-[r:R]->() SET r:L").code(), "42000");
    assert_eq!(error(&e, "MATCH ()-[r:R]->() REMOVE r:R").code(), "42000");
    // A label change of a node the statement deleted.
    assert_eq!(
        error(&e, "MATCH (n:A {k: 1}) DELETE n SET n:Z").code(),
        "22G11"
    );
    integrity(&e);
}

/// rmp #195 AC 3: label changes are invisible to an older snapshot and
/// survive crash recovery, with the label scan and index agreeing.
#[test]
fn label_changes_respect_snapshots_and_survive_recovery() {
    let (d, e) = db();
    rows(&e, "INSERT (:A&L {k: 1}), (:A {k: 2})");
    let mut old = e.begin(Isolation::Snapshot).unwrap();
    assert_eq!(
        rows_in(&mut old, "MATCH (n:L) RETURN n.k AS k", &Params::new()).unwrap(),
        vec![vec![int(1)]]
    );
    rows(&e, "MATCH (n:A {k: 1}) REMOVE n:L");
    rows(&e, "MATCH (n:A {k: 2}) SET n:L");
    assert_eq!(
        rows_in(&mut old, "MATCH (n:L) RETURN n.k AS k", &Params::new()).unwrap(),
        vec![vec![int(1)]]
    );
    old.abort();
    drop(e);
    let e = reopen(d.path());
    assert!(!e.recovered().clean);
    assert_eq!(rows(&e, "MATCH (n:L) RETURN n.k AS k"), vec![vec![int(2)]]);
    assert_eq!(one(&e, "MATCH (n:A) RETURN count(n) AS c"), 2);
    integrity(&e);
}

/// rmp #195 (DECISION 1587): in a graph of a closed graph type, adding a
/// label that leaves the node with no node type fails with G2000 at the
/// end of the statement; a label set of a node type is accepted.
#[test]
fn label_set_in_a_closed_graph_type() {
    let (_d, e) = db();
    rows(
        &e,
        "CREATE GRAPH TYPE t { (:A {k STRING}), (:A&B {k STRING}) }",
    );
    rows(&e, "CREATE GRAPH h TYPED t");
    rows(&e, "USE h INSERT (:A {k: 'x'})");
    assert_eq!(error(&e, "USE h MATCH (n:A) SET n:C").code(), "G2000");
    rows(&e, "USE h MATCH (n:A) SET n:B");
    assert_eq!(one(&e, "USE h MATCH (n:B) RETURN count(n) AS c"), 1);
    integrity(&e);
}

/// Creates graph `h`: `R` joins two `:A`, `S` two `:A&B`, `T` an `:A` to an
/// `:A&B`.
fn labelled_graph(e: &Engine) {
    rows(
        e,
        "CREATE GRAPH h { (a:A {k INT, x INT}), (b:A&B {k INT, x INT}), \
         (a)-[:R {e INT}]->(a), (b)-[:S {e INT}]->(b), (a)-[:T {e INT}]->(b) }",
    );
}

/// How many matches pattern `p` has in graph `h`.
fn in_h(e: &Engine, p: &str) -> i64 {
    one(e, &format!("USE h MATCH {p} RETURN count(*) AS c"))
}

/// rmp #432: a label that `SET` adds or `REMOVE` takes away, and that leaves
/// an edge at the node without an edge type, fails with G2000 and changes
/// nothing, for an outgoing edge, an incoming one and a loop.
#[test]
fn a_label_change_that_breaks_an_edge_fails_with_g2000() {
    let (_d, e) = db();
    labelled_graph(&e);
    rows(
        &e,
        "USE h INSERT (:A {k: 1})-[:R]->(:A {k: 2}), (n:A {k: 3}), (n)-[:R]->(n), \
         (:A&B {k: 4})-[:S]->(:A&B {k: 5}), (m:A&B {k: 6}), (m)-[:S]->(m)",
    );
    for (k, change) in [
        (1, "SET n:B"),
        (2, "SET n:B"),
        (3, "SET n:B"),
        (4, "REMOVE n:B"),
        (5, "REMOVE n:B"),
        (6, "REMOVE n:B"),
        // With a change of properties, and twice.
        (1, "SET n.x = 1, n:B"),
        (2, "SET n:B, n:B, n.x = 1"),
    ] {
        let q = format!("USE h MATCH (n {{k: {k}}}) {change}");
        let err = error(&e, &q);
        assert_eq!(err.code(), "G2000", "{q}: {err}");
        assert!(err.message().contains("no edge type"), "{q}: {err}");
    }
    // Both ends in one statement.
    assert_eq!(error(&e, "USE h MATCH (n:A) SET n:B").code(), "G2000");
    for (p, n) in [
        ("(n:A)", 6),
        ("(n:B)", 3),
        ("(n) WHERE n.x IS NOT NULL", 0),
        ("()-[:R]->()", 2),
        ("(:B)-[:S]->(:B)", 2),
    ] {
        assert_eq!(in_h(&e, p), n, "{p}");
    }
    integrity(&e);
}

/// rmp #432: a label change succeeds at a node without edges, when an
/// earlier clause of the statement deleted or replaces the edges that it
/// would break, and when the node has the label already; a change of
/// properties succeeds at a node with edges.
#[test]
fn a_label_change_that_leaves_valid_edges_succeeds() {
    let (_d, e) = db();
    labelled_graph(&e);
    rows(
        &e,
        "USE h INSERT (:A {k: 1})-[:R]->(:A {k: 2}), (:A {k: 3})-[:R]->(:A {k: 4}), (:A {k: 5})",
    );
    rows(&e, "USE h MATCH (n {k: 5}) SET n:B");
    rows(&e, "USE h MATCH (n {k: 5}) REMOVE n:B");
    rows(&e, "USE h MATCH (n {k: 1}) SET n:A, n.x = 1 REMOVE n:B");
    rows(&e, "USE h MATCH ({k: 1})-[r:R]->(b) DELETE r SET b:B");
    assert_eq!(in_h(&e, "(n:B {k: 2})"), 1);
    rows(
        &e,
        "USE h MATCH (a {k: 3})-[r:R]->(b) DELETE r SET b:B INSERT (a)-[:T]->(b)",
    );
    assert_eq!(in_h(&e, "(:A {k: 3})-[:T]->(:B {k: 4})"), 1);
    assert_eq!(in_h(&e, "()-[]->()"), 1);
    // The new edge is checked in its turn.
    let err = error(&e, "USE h MATCH (n {k: 3}) SET n:B");
    assert_eq!(err.code(), "G2000", "{err}");
    integrity(&e);
}

/// rmp #432: the check of a node with 10 000 edges stops within
/// [`super::CHECK_EVERY`] edges, and stays within the transaction's memory
/// limit whether or not its workspace holds the edges checked. The edges are
/// written past the check, and the label change gives each its type, so all
/// of them are read.
#[test]
fn the_edges_of_a_relabelled_node_are_checked_in_bounds() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const N: usize = 5_000;
    const LIMIT: u64 = 8 << 20;
    let (_d, e) = db();
    labelled_graph(&e);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let id = tx.resolve(&["public", "h"]).unwrap().unwrap().id;
    let g = tx.graph(id).unwrap();
    let a = e.token(TokenKind::Label, "A").unwrap();
    let b = e.token(TokenKind::Label, "B").unwrap();
    let k = e.token(TokenKind::PropertyKey, "k").unwrap();
    let s = e.token(TokenKind::EdgeType, "S").unwrap();
    let hub = tx.create_node(&g, &[a], &[(k, int(0))]).unwrap();
    for _ in 0..N {
        let n = tx.create_node(&g, &[a, b], &[(k, int(1))]).unwrap();
        tx.create_edge(&g, hub, n, s, &[]).unwrap();
        tx.create_edge(&g, n, hub, s, &[]).unwrap();
    }
    tx.commit().unwrap();
    const Q: &str = "USE h MATCH (n:A {k: 0}) SET n:B";
    let mut total = 0;
    for quota in [Some(0), None] {
        *e.core().spill_quota_override.lock().unwrap() = quota;
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.memory_limit = Some(LIMIT);
        let mut c = run(Q, &mut tx, &session(), &Params::new()).unwrap();
        collect(&mut c, &mut tx).unwrap_or_else(|err| panic!("{quota:?}: {err}"));
        assert!(c.iterations() >= 2 * N, "{quota:?}: {}", c.iterations());
        assert!(c.peak_memory() <= LIMIT, "{quota:?}: {}", c.peak_memory());
        total = c.iterations();
        drop(c);
        tx.abort();
    }
    // Stopped inside the edges, whose 10 000 iterations come last.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(Q, &mut tx, &session(), &Params::new()).unwrap();
    let (cancelled, seen) = (total - N, Arc::new(AtomicUsize::new(0)));
    let last = seen.clone();
    c.set_check(Arc::new(move |i| {
        last.store(i, Ordering::SeqCst);
        if i < cancelled {
            return Ok(());
        }
        Err(crate::error::Error::new(
            crate::gqlstatus::codes::C25N14,
            "cancelled",
        ))
    }));
    let err = collect(&mut c, &mut tx).unwrap_err();
    assert_eq!(err.code(), "25N14", "{err}");
    let stopped = seen.load(Ordering::SeqCst);
    assert!(stopped - cancelled <= super::CHECK_EVERY, "{stopped}");
    drop(c);
    drop(tx);
}

/// Fails unless every edge of graph `h` ([`labelled_graph`]) has a type.
fn assert_typed(e: &Engine, what: &str) {
    for p in ["(:B)-[:R]->()", "()-[:R]->(:B)", "(:B)-[:T]->()"] {
        assert_eq!(in_h(e, p), 0, "{what}: {p}");
    }
    let (s, t) = ("()-[:S]->()", "()-[:T]->()");
    assert_eq!(in_h(e, s), in_h(e, "(:B)-[:S]->(:B)"), "{what}: {s}");
    assert_eq!(in_h(e, t), in_h(e, "()-[:T]->(:B)"), "{what}: {t}");
    integrity(e);
}

/// Runs `text` in `tx`; the error of the statement.
fn in_tx(tx: &mut Transaction, text: &str) -> Result<(), Error> {
    rows_in(tx, text, &Params::new()).map(drop)
}

/// Waits until `n` lock requests of `e` wait.
fn until_waiting(e: &Engine, n: usize) {
    crate::test_support::wait_until("lock requests wait", || e.core().mvcc.locks.waiting() >= n);
}

const ISOLATIONS: [Isolation; 2] = [Isolation::Serializable, Isolation::Snapshot];

/// rmp #432: of a transaction that changes the labels of a node and one that
/// inserts an edge at it, only the first commits, the other fails with
/// 25N11, and no edge is left without a type: for every pair of isolation
/// modes, for the source and the target of the edge, whichever goes first,
/// and whether the second waits for the first or starts its statement, on an
/// older snapshot, after the first has committed.
#[test]
fn a_label_change_and_an_edge_insertion_do_not_both_commit() {
    let (_d, e) = db();
    labelled_graph(&e);
    let mut k = 0;
    for (first_mode, second_mode) in ISOLATIONS
        .into_iter()
        .flat_map(|a| ISOLATIONS.map(|b| (a, b)))
    {
        for insert in ["(a)-[:R]->(b)", "(b)-[:R]->(a)"] {
            for (label_first, waits) in [(true, true), (true, false), (false, true), (false, false)]
            {
                let what = format!(
                    "{first_mode:?} then {second_mode:?}, {insert}, label change first: \
                     {label_first}, waits: {waits}"
                );
                let (a, b) = (k, k + 1);
                k += 2;
                rows(
                    &e,
                    &format!("USE h INSERT (:A {{k: {a}}}), (:A {{k: {b}}})"),
                );
                let relabel = format!("USE h MATCH (n {{k: {a}}}) SET n:B");
                let connect = format!("USE h MATCH (a {{k: {a}}}), (b {{k: {b}}}) INSERT {insert}");
                let (q1, q2) = if label_first {
                    (relabel, connect)
                } else {
                    (connect, relabel)
                };
                let mut first = e.begin(first_mode).unwrap();
                let mut second = e.begin(second_mode).unwrap();
                in_tx(&mut first, &q1).unwrap_or_else(|err| panic!("{what}: {err}"));
                let r = if waits {
                    std::thread::scope(|s| {
                        let t = s.spawn(|| in_tx(&mut second, &q2));
                        until_waiting(&e, 1);
                        first.commit().unwrap();
                        t.join().unwrap()
                    })
                } else {
                    first.commit().unwrap();
                    in_tx(&mut second, &q2)
                };
                let err = r.expect_err(&what);
                assert_eq!(err.code(), "25N11", "{what}: {err}");
                drop(second);
                let (labels, edges) = if label_first { (1, 0) } else { (0, 1) };
                assert_eq!(in_h(&e, &format!("(:B {{k: {a}}})")), labels, "{what}");
                assert_eq!(in_h(&e, &format!("({{k: {a}}})-[]-()")), edges, "{what}");
                assert_typed(&e, &what);
            }
        }
    }
}

/// rmp #432: a commit after the snapshot that leaves the edge its type fails
/// nothing: a change of an endpoint's properties, a label added and removed
/// again, and an edge inserted and deleted again at the node whose labels
/// change.
#[test]
fn later_commits_that_keep_the_type_fail_nothing() {
    let (_d, e) = db();
    labelled_graph(&e);
    rows(&e, "USE h INSERT (:A {k: 1}), (:A {k: 2}), (:A {k: 3})");
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    rows(&e, "USE h MATCH (n {k: 1}) SET n.x = 1");
    rows(&e, "USE h MATCH (n {k: 2}) SET n:B");
    rows(&e, "USE h MATCH (n {k: 2}) REMOVE n:B");
    in_tx(
        &mut tx,
        "USE h MATCH (a {k: 1}), (b {k: 2}) INSERT (a)-[:R]->(b), (b)-[:R]->(a)",
    )
    .unwrap();
    tx.commit().unwrap();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    rows(
        &e,
        "USE h MATCH (a {k: 3}), (b {k: 2}) INSERT (a)-[:R]->(b), (b)-[:R]->(a)",
    );
    rows(&e, "USE h MATCH ({k: 3})-[r]-() DELETE r");
    in_tx(&mut tx, "USE h MATCH (n {k: 3}) SET n:B").unwrap();
    tx.commit().unwrap();
    assert_eq!(in_h(&e, "(:B {k: 3})"), 1);
    assert_eq!(in_h(&e, "()-[:R]->()"), 2);
    assert_typed(&e, "after both");
}

/// rmp #432: a label change in a graph of an open type, or of a closed type
/// without edge types, takes no lock that an edge insertion waits for: both
/// run at once and both commit.
#[test]
fn a_label_change_in_an_open_graph_waits_for_no_edge() {
    let (_d, e) = db();
    rows(&e, "INSERT (:A {k: 1}), (:A {k: 2})");
    let mut connect = e.begin(Isolation::Snapshot).unwrap();
    let mut relabel = e.begin(Isolation::Snapshot).unwrap();
    let q = "MATCH (a {k: 1}), (b {k: 2}) INSERT (a)-[:R]->(b)";
    in_tx(&mut connect, q).unwrap();
    in_tx(&mut relabel, "MATCH (n {k: 1}) SET n:B").unwrap();
    connect.commit().unwrap();
    relabel.commit().unwrap();
    assert_eq!(one(&e, "MATCH (:B)-[:R]->(:A) RETURN count(*) AS c"), 1);
    integrity(&e);
}

/// rmp #432: two transactions that each inserted an edge at a node, and so
/// hold its existence lock in S mode, and then each change its labels, do not
/// wait for each other for ever: the second to ask fails with 50N05, and the
/// first goes on, to fail with G2000 for its own edge.
#[test]
fn two_upgrades_to_a_label_change_end_by_deadlock_detection() {
    let (_d, e) = db();
    labelled_graph(&e);
    rows(&e, "USE h INSERT (:A {k: 1}), (:A {k: 2})");
    let connect = "USE h MATCH (a {k: 1}), (b {k: 2}) INSERT (a)-[:R]->(b)";
    let relabel = "USE h MATCH (n {k: 1}) SET n:B";
    let mut one = e.begin(Isolation::Snapshot).unwrap();
    let mut two = e.begin(Isolation::Snapshot).unwrap();
    in_tx(&mut one, connect).unwrap();
    in_tx(&mut two, connect).unwrap();
    std::thread::scope(|s| {
        let t = s.spawn(|| in_tx(&mut one, relabel).unwrap_err());
        until_waiting(&e, 1);
        let err = in_tx(&mut two, relabel).unwrap_err();
        assert_eq!(err.code(), "50N05", "{err}");
        let err = t.join().unwrap();
        assert_eq!(err.code(), "G2000", "{err}");
    });
    drop((one, two));
    assert_typed(&e, "after the deadlock");
}

lpg_test! {
    /// rmp #432: four writers of both isolation modes insert and delete
    /// edges and change labels and properties at a few nodes at once, one to
    /// three statements in each transaction. Each transaction commits or
    /// fails for its data, a conflict or a deadlock, and at the end every
    /// edge has its type.
    fn concurrent_writers_keep_a_closed_graph_in_its_type(ctx) {
        const NODES: u32 = 5;
        let (_d, e) = db();
        labelled_graph(&e);
        for k in 0..NODES {
            rows(&e, &format!("USE h INSERT (:A {{k: {k}}})"));
        }
        let n = ctx.at_least(150);
        let streams: Vec<_> = (0..4).map(|w| ctx.stream(&format!("writer {w}"))).collect();
        let done: Vec<[usize; 3]> = std::thread::scope(|s| {
            let writers: Vec<_> = streams
                .into_iter()
                .map(|mut rng| {
                    let e = &e;
                    s.spawn(move || {
                        // Committed label changes and insertions, conflicts.
                        let mut done = [0usize; 3];
                        for _ in 0..n {
                            let mut tx = e.begin(ISOLATIONS[rng.random_range(0..2)]).unwrap();
                            let mut ops = [0usize; 2];
                            let mut r = Ok(());
                            for _ in 0..rng.random_range(1..=3) {
                                let (i, j) =
                                    (rng.random_range(0..NODES), rng.random_range(0..NODES));
                                let q = match rng.random_range(0..8) {
                                    0..=2 => {
                                        ops[1] += 1;
                                        let l = ["R", "S", "T"][rng.random_range(0..3)];
                                        format!(
                                            "MATCH (a {{k: {i}}}), (b {{k: {j}}}) \
                                             INSERT (a)-[:{l}]->(b)"
                                        )
                                    }
                                    3 => format!("MATCH (n {{k: {i}}}) SET n.x = {j}"),
                                    4 | 5 => format!("MATCH ({{k: {i}}})-[r]-() DELETE r"),
                                    c => {
                                        ops[0] += 1;
                                        let c = ["SET", "REMOVE"][c - 6];
                                        format!("MATCH (n {{k: {i}}}) {c} n:B")
                                    }
                                };
                                r = in_tx(&mut tx, &format!("USE h {q}"));
                                if r.is_err() {
                                    break;
                                }
                            }
                            let r = match r {
                                Ok(()) => tx.commit().map(drop).map_err(Error::from),
                                Err(err) => Err(err),
                            };
                            match r {
                                Ok(()) => {
                                    done[0] += ops[0];
                                    done[1] += ops[1];
                                }
                                Err(err) => {
                                    assert!(
                                        ["G2000", "25N11", "50N05"].contains(&err.code()),
                                        "{err}"
                                    );
                                    done[2] += usize::from(err.code() != "G2000");
                                }
                            }
                        }
                        done
                    })
                })
                .collect();
            writers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        println!("label changes, insertions, conflicts by writer: {done:?}");
        for (i, what) in ["label changes", "insertions"].into_iter().enumerate() {
            assert!(done.iter().any(|d| d[i] > 0), "no {what}: {done:?}");
        }
        assert_typed(&e, "at the end");
    }
}

lpg_test! {
    /// rmp #432: seeded inserts, label changes, property changes and edge
    /// deletions in a closed graph each succeed or fail as a model of the
    /// type says, and at the end every edge has its type.
    fn a_closed_graph_keeps_its_type_under_seeded_changes(ctx) {
        let (_d, e) = db();
        labelled_graph(&e);
        // Whether each node has the label `B`; the edges, by their `e`.
        let mut nodes: Vec<bool> = Vec::new();
        let mut edges: std::collections::BTreeMap<usize, (usize, usize)> =
            std::collections::BTreeMap::new();
        let mut relabels = [0usize; 2];
        for step in 0..ctx.at_least(250) {
            if nodes.len() < 4 || ctx.next_in(0..8u8) == 0 {
                let b = ctx.next_in(0..2u8) == 0;
                let labels = if b { "A&B" } else { "A" };
                rows(&e, &format!("USE h INSERT (:{labels} {{k: {}}})", nodes.len()));
                nodes.push(b);
                continue;
            }
            let (i, j) = (ctx.next_in(0..nodes.len()), ctx.next_in(0..nodes.len()));
            let incident = edges.values().any(|&(s, t)| s == i || t == i);
            let (text, ok) = match ctx.next_in(0..6u8) {
                0 | 1 => {
                    let (l, src, dst) =
                        *ctx.pick(&[("R", false, false), ("S", true, true), ("T", false, true)]);
                    let ok = nodes[i] == src && nodes[j] == dst;
                    if ok {
                        edges.insert(step, (i, j));
                    }
                    let q = format!(
                        "MATCH (a {{k: {i}}}), (b {{k: {j}}}) INSERT (a)-[:{l} {{e: {step}}}]->(b)"
                    );
                    (q, ok)
                }
                2 => (format!("MATCH (n {{k: {i}}}) SET n.x = {step}"), true),
                // Some edges always stay, so that label changes meet them.
                3 => match edges.keys().next().copied() {
                    Some(id) if edges.len() > 3 => {
                        edges.remove(&id);
                        (format!("MATCH ()-[r {{e: {id}}}]->() DELETE r"), true)
                    }
                    _ => continue,
                },
                n => {
                    let add = n == 4;
                    let ok = nodes[i] == add || !incident;
                    if nodes[i] != add {
                        relabels[usize::from(ok)] += 1;
                    }
                    if ok {
                        nodes[i] = add;
                    }
                    let change = if add { "SET" } else { "REMOVE" };
                    (format!("MATCH (n {{k: {i}}}) {change} n:B"), ok)
                }
            };
            let text = format!("USE h {text}");
            if ok {
                rows(&e, &text);
            } else {
                assert_eq!(error(&e, &text).code(), "G2000", "step {step}: {text}");
            }
        }
        assert!(relabels.iter().all(|&n| n > 0), "refused and accepted: {relabels:?}");
        let b = nodes.iter().filter(|b| **b).count() as i64;
        assert_eq!((in_h(&e, "(n)"), in_h(&e, "(n:B)")), (nodes.len() as i64, b));
        assert_eq!(in_h(&e, "()-[]->()"), edges.len() as i64);
        assert_typed(&e, "at the end");
    }
}

/// rmp #210: a `DETACH DELETE` of a node with 400 edges, and a `DELETE` of
/// 400 edges, each in one statement, leave more garbage entries than one
/// chunk of a collection pass; a pass stopped after its first chunk has
/// removed the edge records but not all their delete-stamped adjacency
/// entries, and the integrity check finds no problem then, nor after the
/// next pass.
#[test]
fn deletes_spanning_two_collection_chunks_pass_the_integrity_check() {
    let (_d, e) = db();
    pause_gc(&e);
    let pass_one_chunk = || {
        {
            let mut t = e.core().mvcc.gc_trace();
            t.stop_after_chunks = t.chunk_batches + 1;
        }
        assert!(crate::tx::gc::pass(e.core()).is_err(), "the pass stops");
        integrity(&e);
        e.core().mvcc.gc_trace().stop_after_chunks = 0;
        crate::tx::gc::pass(e.core()).unwrap();
        integrity(&e);
    };
    let star = || {
        let mut p = Params::new();
        p.insert(
            "l".into(),
            Value::List((0..400).map(int).collect::<Vec<_>>().into()),
        );
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        rows_in(&mut tx, "INSERT (:H {k: 1}), (:X {k: 2})", &p).unwrap();
        rows_in(
            &mut tx,
            "MATCH (h:H), (x:X) FOR i IN $l INSERT (h)-[:R]->(x)",
            &p,
        )
        .unwrap();
        tx.commit().unwrap();
    };
    star();
    let (_, n) = counted(&e, "MATCH (h:H) DETACH DELETE h");
    assert_eq!((n.nodes_deleted, n.edges_deleted), (1, 400));
    pass_one_chunk();
    rows(&e, "MATCH (x:X) DELETE x");
    star();
    let (_, n) = counted(&e, "MATCH (:H)-[r:R]->(:X) DELETE r");
    assert_eq!((n.nodes_deleted, n.edges_deleted), (0, 400));
    pass_one_chunk();
    assert_eq!(one(&e, "MATCH ()-[r]->() RETURN count(r) AS c"), 0);
}

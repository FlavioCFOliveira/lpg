//! Tests of the adjacency kept for the nodes whose edges `Expand(Into)`
//! checks again and again (rmp #535): the rows and their order are those of a
//! plain reading of the adjacency, the reads grow with the nodes and not with
//! the pairs, and nothing is held after the statement.

use std::collections::HashMap;

use rand::RngExt;
use rand::seq::IndexedRandom;

use super::adjacency::{Adjacency, Pace};
use super::tests::support::{rows, rows_in, session};
use super::{Params, collect, profile, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::query::plan::Description;
use crate::storage::engine::Engine;
use crate::storage::graph::{Adj, IN, OUT, UND};
use crate::test_support::lpg_test;
use crate::tx::tests::{db, db_with_cap};
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

/// Every direction set: how a pattern writes it, and the directions of the
/// entries it matches, in the order in which they are returned.
const DIRS: [([&str; 2], &[u8]); 7] = [
    (["-", "->"], &[OUT]),
    (["<-", "-"], &[IN]),
    (["~", "~"], &[UND]),
    (["<-", "->"], &[OUT, IN]),
    (["<~", "~"], &[IN, UND]),
    (["~", "~>"], &[OUT, UND]),
    (["-", "-"], &[OUT, IN, UND]),
];

/// The rows of a check of `pairs` in `dirs`, for edges of type `ty` or any:
/// each pair with each of its edges, from the whole adjacency of its first
/// node.
fn plain(
    tx: &mut Transaction,
    pairs: &[Vec<Value>],
    dirs: &[u8],
    ty: Option<u64>,
) -> Vec<Vec<Value>> {
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut whole: HashMap<u64, Vec<Adj>> = HashMap::new();
    let mut out = Vec::new();
    for p in pairs {
        let (Value::Node(a), Value::Node(b)) = (&p[0], &p[1]) else {
            panic!("two nodes: {p:?}")
        };
        let entries = whole.entry(*a).or_insert_with(|| {
            dirs.iter()
                .flat_map(|d| tx.expand(&g, *a, *d, ty).unwrap())
                .collect()
        });
        for e in entries.iter().filter(|e| e.nbr == *b) {
            // A directed self-loop has two entries and is one edge.
            if e.dir != IN || a != b || !dirs.contains(&OUT) {
                out.push(vec![p[0].clone(), p[1].clone(), Value::Edge(e.edge)]);
            }
        }
    }
    out
}

/// The edge check of a pattern of `dirs` and `ty` between the bound `a` and
/// `b`.
fn check(dirs: [&str; 2], ty: &str) -> String {
    format!("MATCH (a){}[e{ty}]{}(b)", dirs[0], dirs[1])
}

lpg_test! {
    /// The check of every pair of two sets of nodes returns the edges of a
    /// plain reading of the adjacency, in its order: for every direction set,
    /// typed and untyped, with parallel edges, self-loops and nodes of many
    /// edges, for the committed state and with the changes of the own
    /// transaction, with and without a read set, in a statement that reads and
    /// in one that writes, with and without memory to keep the adjacency.
    fn the_checks_return_what_a_plain_reading_returns(ctx) {
        let mut rng = ctx.stream("graph");
        for cap in [64 << 20, 2 << 20] {
            let (_d, e) = db_with_cap(cap);
            // Under the smaller cap an operator may take 128 KiB: the counts and
            // the adjacency are refused and dropped.
            rows(&e, "FOR i IN [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17] \
                      INSERT (:A {i: i})");
            rows(&e, "FOR i IN [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19] \
                      INSERT (:B {i: i})");
            // Some nodes are in both sets, for the self-loops.
            rows(&e, "MATCH (a:A) WHERE a.i < 6 SET a:B");
            let types: Vec<u64> = ["T", "U"]
                .iter()
                .map(|t| e.token(TokenKind::EdgeType, t).unwrap())
                .collect();
            let change = |tx: &mut Transaction, rng: &mut rand::rngs::ChaCha8Rng, n: usize| {
                let ids = |tx: &mut Transaction, l: &str| -> Vec<u64> {
                    rows_in(tx, &format!("MATCH (n:{l}) RETURN n"), &Params::new())
                        .unwrap()
                        .iter()
                        .map(|r| match r[0] {
                            Value::Node(n) => n,
                            _ => panic!("a node"),
                        })
                        .collect()
                };
                let (a, b) = (ids(tx, "A"), ids(tx, "B"));
                let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
                for _ in 0..n {
                    // Two nodes of many edges, and few pairs with many.
                    let x = if rng.random_bool(0.4) { a[rng.random_range(0..2)] } else { *a.choose(rng).unwrap() };
                    let y = if rng.random_bool(0.3) { b[rng.random_range(0..2)] } else { *b.choose(rng).unwrap() };
                    let (x, y) = if rng.random_bool(0.5) { (x, y) } else { (y, x) };
                    let y = if rng.random_bool(0.05) { x } else { y };
                    let ty = *types.choose(rng).unwrap();
                    if rng.random_bool(0.3) {
                        tx.create_undirected_edge(&g, x, y, ty, &[]).unwrap();
                    } else {
                        tx.create_edge(&g, x, y, ty, &[]).unwrap();
                    }
                }
            };
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            change(&mut tx, &mut rng, 600);
            tx.commit().unwrap();
            for (isolation, auto, own) in [
                (Isolation::Serializable, true, false),
                (Isolation::Serializable, false, false),
                (Isolation::Serializable, false, true),
                (Isolation::Snapshot, false, false),
                (Isolation::Snapshot, false, true),
            ] {
                let mut tx = e.begin(isolation).unwrap();
                if own {
                    change(&mut tx, &mut rng, 200);
                    rows_in(&mut tx, "MATCH (:A)-[e:T]-(:B {i: 3}) DELETE e", &Params::new())
                        .unwrap();
                }
                let sets = ["MATCH (a:A), (b:B)", "MATCH (b:B), (a:A)"];
                let set = sets.choose(&mut rng).unwrap();
                let pairs = rows_in(&mut tx, &format!("{set} RETURN a, b"), &Params::new()).unwrap();
                tx.auto_commit = auto;
                for (dirs, read) in DIRS {
                    for ty in [None, Some(0)] {
                        let text = check(dirs, if ty.is_some() { ":T" } else { "" });
                        let want =
                            plain(&mut tx, &pairs, read, ty.map(|t: usize| types[t]));
                        let q = format!("{set} RETURN a, b NEXT {text} RETURN a, b, e");
                        let got = rows_in(&mut tx, &q, &Params::new()).unwrap();
                        assert_eq!(got, want, "{q}, {isolation:?}, own changes: {own}");
                        // A bound edge between bound nodes.
                        let q = format!("{set} RETURN a, b NEXT {text} RETURN a, b, e NEXT {text} RETURN a, b, e");
                        let got = rows_in(&mut tx, &q, &Params::new()).unwrap();
                        assert_eq!(got, want, "{q}, {isolation:?}, own changes: {own}");
                    }
                }
                if auto {
                    tx.commit().unwrap();
                    continue;
                }
                // A statement that writes between two checks of the same pairs,
                // then again, now over its own writes.
                let all = [OUT, IN, UND];
                let text = check(["-", "-"], ":T");
                for _ in 0..2 {
                    let mut joined = plain(&mut tx, &pairs, &all, Some(types[0]));
                    joined.iter_mut().for_each(|r| r.truncate(2));
                    joined.dedup();
                    let q = format!(
                        "{set} RETURN a, b NEXT {text} RETURN a, b, COUNT(e) AS n GROUP BY a, b \
                         NEXT INSERT (a)-[:T]->(b) RETURN a, b NEXT {text} RETURN a, b, e"
                    );
                    let got = rows_in(&mut tx, &q, &Params::new()).unwrap();
                    let want = plain(&mut tx, &joined, &all, Some(types[0]));
                    assert_eq!(got, want, "{q}, {isolation:?}, own changes: {own}");
                }
                tx.abort();
            }
        }
    }
}

/// The operator `name` of `d`, the first in pre-order.
fn find<'a>(d: &'a Description, name: &str) -> Option<&'a Description> {
    if d.name == name {
        return Some(d);
    }
    d.children.iter().find_map(|c| find(c, name))
}

/// The pairs, and the entries and pages read, of the `Expand(Into)` of `q`.
fn reads(e: &Engine, q: &str, auto: bool) -> (u64, u64) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.auto_commit = auto;
    let mut c = profile(q, &mut tx, &session(), &Params::new()).unwrap();
    collect(&mut c, &mut tx).unwrap();
    let d = c.profile().unwrap();
    let p = find(&d, "Expand(Into)")
        .unwrap_or_else(|| panic!("{q}: {d:?}"))
        .profile
        .unwrap();
    tx.commit().unwrap();
    (p.entries_read, p.hits + p.misses)
}

/// The reads of the checks of 12 nodes against `n` others do not grow with
/// `n`, from either end of the pattern, for every direction set, typed and
/// untyped, and stay within what the 12 nodes cost.
#[test]
fn the_reads_grow_with_the_nodes_and_not_with_the_pairs() {
    let (_d, e) = db();
    let list = |n: usize| {
        let l: Vec<String> = (0..n).map(|i| i.to_string()).collect();
        format!("[{}]", l.join(","))
    };
    rows(&e, &format!("FOR i IN {} INSERT (:A {{i: i}})", list(12)));
    rows(&e, &format!("FOR i IN {} INSERT (:B {{i: i}})", list(480)));
    for edge in ["-[:T]->", "<-[:T]-", "~[:T]~", "-[:U]->"] {
        rows(
            &e,
            &format!(
                "MATCH (a:A), (b:B) WHERE b.i < 60 AND MOD(a.i + b.i, 12) = 0 INSERT (a){edge}(b)"
            ),
        );
    }
    for (dirs, read) in DIRS {
        for ty in ["", ":T"] {
            for from_b in [false, true] {
                // In a transaction with a read set, only the typed check.
                for auto in [true, false] {
                    let text = if from_b {
                        check(dirs, ty)
                            .replace("(a)", "(x)")
                            .replace("(b)", "(a)")
                            .replace("(x)", "(b)")
                    } else {
                        check(dirs, ty)
                    };
                    let q = |n: usize| {
                        format!(
                            "MATCH (a:A), (b:B) WHERE b.i < {n} RETURN a, b NEXT {text} RETURN e"
                        )
                    };
                    let (few, many) = (reads(&e, &q(120), auto), reads(&e, &q(480), auto));
                    if !auto && ty.is_empty() {
                        assert!(2 * many.1 > 3 * few.1, "{}: {few:?}, {many:?}", q(480));
                        continue;
                    }
                    // A cursor for a chunk may stop at a leaf's end, so the
                    // plan of the larger one is not read again.
                    assert_eq!(few, many, "{}", q(480));
                    // 16 checks, or as many as the entries of the node need,
                    // each of a few descents of at most three levels.
                    let descents = 12 * 40 * read.len() as u64;
                    let per = if ty.is_empty() { 12 } else { 3 };
                    assert!(many.1 <= descents * per, "{}: {many:?}", q(480));
                }
            }
        }
    }
}

/// A node of many edges is not read for a few checks of it, and is in memory
/// after at most twice as many checks as it has edges, within one window.
#[test]
fn a_node_of_many_edges_is_read_once_its_checks_have_paid_for_it() {
    const DEGREE: usize = 2_000;
    let (_d, e) = db();
    let l: Vec<String> = (0..7_000).map(|i| i.to_string()).collect();
    rows(&e, "INSERT (:Hub)");
    rows(
        &e,
        &format!("FOR i IN [{}] INSERT (:B {{i: i}})", l.join(",")),
    );
    rows(
        &e,
        &format!("MATCH (a:Hub), (b:B) WHERE b.i < {DEGREE} INSERT (a)-[:T]->(b)"),
    );
    let q = |n: usize| {
        format!(
            "MATCH (a:Hub), (b:B) WHERE b.i < {n} RETURN a, b NEXT MATCH (a)-[e:T]->(b) RETURN e"
        )
    };
    // Each check reads its one entry; 15 of them do not read the node.
    assert!(reads(&e, &q(15), true).0 <= 16);
    // Whatever the number of checks, the entries read are the checks' own and
    // at most as many again, and a chunk that a leaf ends.
    for n in [16, 100, 255, 256, 1_000] {
        let (entries, _) = reads(&e, &q(n), true);
        assert!(entries <= 3 * n as u64 + 2, "{n} checks: {entries}");
    }
    let all = reads(&e, &q(2 * DEGREE), true);
    assert_eq!(all, reads(&e, &q(7_000), true));
}

/// What a statement keeps is charged, and given back when an operator is
/// refused memory and when the statement ends.
#[test]
fn the_adjacency_kept_is_charged_and_given_back() {
    let (_d, e) = db();
    let l: Vec<String> = (0..100).map(|i| i.to_string()).collect();
    for n in ["A", "B"] {
        rows(
            &e,
            &format!("FOR i IN [{}] INSERT (:{n} {{i: i}})", l.join(",")),
        );
    }
    rows(
        &e,
        "MATCH (a:A), (b:B) WHERE MOD(a.i + b.i, 10) = 0 INSERT (a)-[:T]->(b)",
    );
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let q = "MATCH (a:A), (b:B) RETURN a, b NEXT MATCH (a)-[e:T]->(b) RETURN e";
    let before = tx.memory_held();
    let mut c = run(q, &mut tx, &session(), &Params::new()).unwrap();
    assert_eq!(collect(&mut c, &mut tx).unwrap().len(), 1_000);
    let (nodes, bytes) = c.st.adjacency.held();
    assert!((1..=200).contains(&nodes), "{nodes}");
    assert!(bytes > 0 && tx.memory_held() >= before + bytes);
    assert!(c.st.adjacency.empty());
    assert_eq!(c.st.adjacency.held(), (0, 0));
    assert!(!c.st.adjacency.empty());
    drop(c);
    assert_eq!(tx.memory_held(), before);
    assert_eq!(Adjacency::new(true).held(), (0, 0));
}

/// A serializable transaction that checked pairs from the adjacency it keeps
/// conflicts with an edge that another transaction adds between a pair it
/// checked, and not with one that joins the same node to a node it did not
/// check.
#[test]
fn a_kept_adjacency_conflicts_with_the_pairs_checked_only() {
    let (_d, e) = db();
    let l: Vec<String> = (0..40).map(|i| i.to_string()).collect();
    rows(&e, "INSERT (:A {i: 0})");
    for n in ["B", "C"] {
        rows(
            &e,
            &format!("FOR i IN [{}] INSERT (:{n} {{i: i}})", l.join(",")),
        );
    }
    rows(
        &e,
        "MATCH (a:A), (b:B) WHERE MOD(a.i + b.i, 10) = 0 INSERT (a)-[:T]->(b)",
    );
    // Among the last pairs, when the only `A` is in memory.
    for (other, conflicts) in [("(b:B {i: 38})", true), ("(b:C {i: 38})", false)] {
        for edge in ["(a)-[:T]->(b)", "(b)-[:T]->(a)"] {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let q = "MATCH (a:A), (b:B) RETURN a, b NEXT MATCH (a)-[e:T]-(b) RETURN e";
            let mut c = run(q, &mut tx, &session(), &Params::new()).unwrap();
            assert!(collect(&mut c, &mut tx).unwrap().len() >= 4);
            assert_eq!(c.st.adjacency.held().0, 1);
            drop(c);
            rows_in(&mut tx, "INSERT (:Z)", &Params::new()).unwrap();
            rows(&e, &format!("MATCH (a:A), {other} INSERT {edge}"));
            assert_eq!(tx.commit().is_err(), conflicts, "{other} {edge}");
        }
    }
}

/// Two nodes that more edges than a chunk join: their check is made in the
/// tree, also when the node is in memory, and returns each edge once.
#[test]
fn a_pair_of_more_edges_than_a_chunk_is_checked_in_the_tree() {
    let (_d, e) = db();
    let l: Vec<String> = (0..1500).map(|i| i.to_string()).collect();
    rows(&e, "INSERT (:A {i: 0}), (:B {i: 0}), (:B {i: 1})");
    rows(
        &e,
        &format!(
            "FOR i IN [{}] MATCH (a:A), (b:B {{i: 0}}) INSERT (a)-[:T]->(b)",
            l.join(",")
        ),
    );
    rows(&e, "MATCH (a:A), (b:B {i: 1}) INSERT (a)<-[:T]-(b)");
    let turns: Vec<String> = (0..2500).map(|i| i.to_string()).collect();
    let q = format!(
        "MATCH (a:A), (b:B {{i: 1}}) FOR t IN [{}] RETURN a, b, t \
         NEXT MATCH (a)-[e:T]-(b) RETURN a, COUNT(e) AS n GROUP BY a \
         NEXT MATCH (b:B) RETURN a, b, n \
         NEXT MATCH (a)-[f:T]-(b) RETURN b.i AS i, n, COUNT(f) AS m, COUNT(DISTINCT f) AS d \
         GROUP BY i, n ORDER BY i",
        turns.join(",")
    );
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = run(&q, &mut tx, &session(), &Params::new()).unwrap();
    let got = collect(&mut c, &mut tx).unwrap();
    assert!(c.st.adjacency.held().0 >= 1, "the node is in memory");
    drop(c);
    tx.abort();
    let int = Value::Int;
    assert_eq!(
        got,
        [
            [int(0), int(2500), int(1500), int(1500)],
            [int(1), int(2500), int(1), int(1)]
        ]
    );
}

/// After a window that did not pay, 1, 2, 4, 8 and then 16 windows pass; one
/// that pays ends it.
#[test]
fn the_windows_that_do_not_pay_are_followed_by_longer_pauses() {
    let mut p = Pace::default();
    let mut pause = |answered| {
        let mut n = 0;
        while !p.counts() {
            n += 1;
        }
        // The first check of the window is counted above.
        for _ in 1..4096 {
            assert!(p.counts());
        }
        p.answered = answered;
        n / 4096
    };
    let pauses: Vec<u32> = [0, 255, 0, 0, 0, 0, 256, 0, 256, 0]
        .map(&mut pause)
        .to_vec();
    assert_eq!(pauses, [0, 1, 2, 4, 8, 16, 16, 0, 1, 0]);
}

/// Checks whose nodes do not repeat, then checks of the same operator whose
/// source does: the later repeats are found, and the rows are those of the
/// data.
#[test]
fn repeats_after_many_checks_without_any_are_found() {
    let (_d, e) = db();
    let list = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    rows(
        &e,
        &format!(
            "FOR i IN [{}] INSERT (:A {{i: i}})-[:T]->(:B {{i: i}})",
            list(9000)
        ),
    );
    rows(
        &e,
        &format!(
            "MATCH (a:A {{i: 0}}) FOR i IN [{}] INSERT (a)-[:H]->(:C {{i: i}})",
            list(9000)
        ),
    );
    rows(
        &e,
        "MATCH (a:A {i: 0})-[:H]->(c:C) WHERE MOD(c.i, 300) = 0 INSERT (a)-[:T]->(c)",
    );
    let q = |second: &str| {
        format!(
            "MATCH (a:A)-[:T]->(b:B) RETURN a, b{second} \
             NEXT MATCH (a)-[e:T]->(b) RETURN COUNT(e) AS n"
        )
    };
    let more = " UNION ALL MATCH (a:A)-[:H]->(b:C) RETURN a, b";
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    for (text, n, kept) in [(q(""), 9000, 0), (q(more), 9030, 1)] {
        let mut c = run(&text, &mut tx, &session(), &Params::new()).unwrap();
        assert_eq!(collect(&mut c, &mut tx).unwrap(), [[Value::Int(n)]]);
        assert_eq!(c.st.adjacency.held().0, kept, "{text}");
    }
    tx.abort();
}

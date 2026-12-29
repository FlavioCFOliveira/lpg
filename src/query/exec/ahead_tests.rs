//! Tests of the leaves found ahead of the reads of a batch (rmp #681): a
//! statement does the same with them as without, in every respect that can be
//! seen, and finds them only for reads that lie apart.

use rand::RngExt;
use rand::seq::SliceRandom;

use super::ahead::FORCED;
use super::tests::support::{rows, session};
use super::{Params, collect, run};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::tests::{db, db_with_cap};
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

/// What a statement did.
struct Seen {
    rows: Vec<Vec<Value>>,
    error: Option<String>,
    warnings: String,
    entries: u64,
    /// The read set, interval by interval.
    reads: String,
    peak: u64,
    held: u64,
}

/// Checks that `a` and `b` are equal, naming what differs.
fn same(a: &Seen, b: &Seen, what: &str) {
    assert!(a.rows == b.rows, "rows: {what}");
    assert_eq!(a.error, b.error, "error: {what}");
    assert_eq!(a.warnings, b.warnings, "warnings: {what}");
    assert_eq!(a.entries, b.entries, "entries read: {what}");
    assert!(a.reads == b.reads, "read set: {what}");
    assert_eq!(a.peak, b.peak, "peak memory: {what}");
    assert_eq!(a.held, b.held, "memory held: {what}");
}

/// Runs `text` in `tx`, up to `limit` batches, with leaves found for every
/// batch, for none, or as the operators decide, and returns what it did and
/// the reads that used a leaf found ahead.
fn seen(tx: &mut Transaction, text: &str, forced: Option<bool>, limit: usize) -> (Seen, u64) {
    FORCED.set(forced);
    let used = tx.used_ahead();
    let entries = tx.entries_read;
    let mut c = run(text, tx, &session(), &Params::new()).unwrap();
    let (mut rows, mut error) = (Vec::new(), None);
    for _ in 0..limit {
        match c.next_batch(tx) {
            Ok(Some(b)) => rows.extend(b.rows().map(<[Value]>::to_vec)),
            Ok(None) => break,
            Err(e) => {
                error = Some(format!("{e:?}"));
                break;
            }
        }
    }
    FORCED.set(None);
    let warnings = format!("{:?}", c.warnings());
    let peak = c.peak_memory();
    drop(c);
    let s = Seen {
        rows,
        error,
        warnings,
        entries: tx.entries_read - entries,
        reads: format!("{:?}", tx.reads.all_intervals()),
        peak,
        held: tx.memory_held(),
    };
    (s, tx.used_ahead() - used)
}

/// A graph of `n` nodes `:N` with a number `i`, a text and, for most, a
/// divisor `d` that is seldom 0, joined by random edges, so that the
/// neighbours of nodes that follow one another lie anywhere.
fn random_graph(e: &Engine, n: usize, rng: &mut rand::rngs::ChaCha8Rng) {
    rows(
        e,
        "INSERT (:N {i: 0, d: 0, t: 'x'})-[:T {w: 1}]->(:M), (:N)~[:U]~(:M)",
    );
    let label = e.token(TokenKind::Label, "N").unwrap();
    let types = ["T", "U"].map(|t| e.token(TokenKind::EdgeType, t).unwrap());
    let [i, d, t] = ["i", "d", "t"].map(|k| e.token(TokenKind::PropertyKey, k).unwrap());
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut nodes = Vec::new();
    for k in 0..n {
        let mut props = vec![
            (i, Value::Int(k as i64)),
            (t, Value::String("text".repeat(20).into())),
        ];
        if rng.random_bool(0.9) {
            let v = i64::from(rng.random_range(0..2_000) > 0);
            props.push((d, Value::Int(v)));
        }
        props.sort_by_key(|p| p.0);
        nodes.push(tx.create_node(&g, &[label], &props).unwrap());
    }
    let mut order = nodes.clone();
    for _ in 0..2 {
        order.shuffle(rng);
        for (a, b) in nodes.iter().zip(&order) {
            let ty = types[rng.random_range(0..2)];
            if rng.random_bool(0.2) {
                tx.create_undirected_edge(&g, *a, *b, ty, &[]).unwrap();
            } else {
                tx.create_edge(&g, *a, *b, ty, &[]).unwrap();
            }
        }
    }
    tx.commit().unwrap();
}

/// Statements that read the records and the adjacency of nodes that lie
/// apart: typed, untyped and in every direction; with a predicate that ends a
/// row before the read, that fails in a row, or that runs a subquery; ended
/// early by a `LIMIT`; reading a node twice; and one that writes.
const STATEMENTS: [&str; 18] = [
    "MATCH (a:N)-[:T]->(b) WHERE b.i < 900 RETURN a, b",
    "MATCH (a:N)-[:T]->(b)-[:T]->(c) RETURN b, c",
    "MATCH (a:N)-[e]->(b)-[f]->(c) WHERE c.i > a.i RETURN a, c, e, f",
    "MATCH (a:N)-[:U]-(b)<-[e]-(c) WHERE b.t = c.t AND c.d = 1 RETURN b, c.i, e",
    "MATCH (a:N)~[:U]~(b)-[]-(c) RETURN a, b, c",
    "MATCH (a:N)-[]->(b)-[]->(c) WHERE a.i < 500 AND c.i / b.d > 3 RETURN a, b, c",
    "MATCH (a:N)-[]->(b) WHERE b.i / b.d >= 0 RETURN b.i",
    "MATCH (a:N)-[]->(b)-[]->(c) WHERE b.i > 100 RETURN a, c.i LIMIT 7",
    "MATCH (a:N)-[]->(b)-[]->(c) WHERE b.i / b.d >= 0 RETURN a, c.i OFFSET 40 LIMIT 700",
    "MATCH (a:N)-[]->(b) WHERE EXISTS {(b)-[]->(c) WHERE c.i > b.i} RETURN a, b.i",
    "MATCH (a:N)-[]->{1,2}(b) WHERE a.i < 300 AND b.i > 200 RETURN a, b",
    "MATCH (a:N)-[]->(b) WHERE b.i IS NOT NULL RETURN SUM(b.i / 7) AS s, COUNT(*) AS n",
    "MATCH (a:M)-[]-(b) WHERE b.i = 0 RETURN a, b",
    "MATCH (a:N)-[]->(b) WHERE b.i < 400 SET a.d = b.i RETURN a, b",
    // The planner cannot turn these round.
    "MATCH (a:N) RETURN a NEXT MATCH (a)-[:T]->(b) WHERE b.i < 900 RETURN a, b.i, b.d",
    "MATCH (a:N) RETURN a NEXT MATCH (a)-[]->(b) RETURN b NEXT MATCH (b)-[e]-(c) RETURN b, e, c",
    "MATCH (a:N) RETURN a NEXT MATCH (a)-[]->(b) WHERE b.i / b.d >= 0 RETURN b.i",
    "MATCH (a:N) RETURN a NEXT MATCH (a)-[]->(b) WHERE a.i > 1100 AND b.i > 9 RETURN b.i LIMIT 90",
];

lpg_test! {
    /// Rows and their order, error, warnings, entries read, read set, peak
    /// and held memory are the same whether the leaves are found for every
    /// batch, for none or as the operators decide: serializable and snapshot,
    /// over the committed state and over the transaction's own changes, with
    /// much memory and with little, for a stream read to its end and for one
    /// dropped after its first batch.
    fn a_statement_does_the_same_with_leaves_found_ahead(ctx) {
        let mut rng = ctx.stream("graph");
        let (mut used, mut chosen, mut errors) = (0, 0, 0);
        for cap in [512 << 20, 8 << 20] {
            let (_d, e) = db_with_cap(cap);
            random_graph(&e, 2_500, &mut rng);
            for text in STATEMENTS {
                for (isolation, own) in [
                    (Isolation::Serializable, false),
                    (Isolation::Serializable, true),
                    (Isolation::Snapshot, false),
                ] {
                    let limit = if rng.random_bool(0.3) { 1 } else { usize::MAX };
                    // The first run compiles the statement, which reads the
                    // catalog; the others take the plan from the cache.
                    let forced = [None, Some(false), Some(true), None];
                    let [_, none, all, some] = forced.map(|forced| {
                        let mut tx = e.begin(isolation).unwrap();
                        if own {
                            let q = "MATCH (n:N) WHERE MOD(n.i, 7) = 0 SET n.i = n.i + 1";
                            let mut c = run(q, &mut tx, &session(), &Params::new()).unwrap();
                            collect(&mut c, &mut tx).unwrap();
                        }
                        let r = seen(&mut tx, text, forced, limit);
                        tx.abort();
                        r
                    });
                    let what = format!("{text}, {isolation:?}, own {own}, cap {cap}, limit {limit}");
                    same(&none.0, &all.0, &format!("all batches: {what}"));
                    same(&none.0, &some.0, &format!("as decided: {what}"));
                    assert_eq!(none.1, 0, "{what}");
                    used += all.1;
                    chosen += some.1;
                    errors += u64::from(none.0.error.is_some());
                }
            }
        }
        assert!(used > 100_000, "{used} reads used a leaf found ahead");
        assert!(chosen > 10_000, "{chosen} reads used one where operators chose");
        assert!(errors > 5, "{errors} statements failed");
    }
}

/// The operators find leaves for reads that lie apart, from the second batch
/// on, for the records and for the adjacency; not for a scan in the order of
/// the identifiers, not for records in the element cache, not for a short
/// statement.
#[test]
fn leaves_are_found_ahead_only_for_reads_that_lie_apart() {
    let (_d, e) = db();
    let mut rng = rand::SeedableRng::seed_from_u64(681);
    random_graph(&e, 6_000, &mut rng);
    let used = |text: &str| {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let r = seen(&mut tx, text, None, usize::MAX);
        assert!(r.0.error.is_none(), "{text}: {:?}", r.0.error);
        tx.abort();
        (r.0.rows.len(), r.1)
    };
    // Records: 1 024 of about 5 000 rows are read before the first search.
    let (_, n) =
        used("MATCH (a:N) RETURN a NEXT MATCH (a)-[:T]->(b) WHERE b.i >= 0 RETURN COUNT(*) AS n");
    assert!(n > 2_500, "{n} records");
    // Adjacency.
    let (_, n) = used(
        "MATCH (a:N) RETURN a NEXT MATCH (a)-[:T]->(b) RETURN b NEXT MATCH (b)-[:T]->(c) RETURN COUNT(c) AS n",
    );
    assert!(n > 2_500, "{n} expansions");
    for text in [
        "MATCH (a:N) WHERE a.i >= 0 RETURN COUNT(*) AS n",
        "MATCH (a:N)-[:T]->(b) RETURN COUNT(b) AS n",
        "MATCH (a:N) WHERE a.i < 60 MATCH (a)-[:T]->(b) WHERE b.i >= 0 RETURN b.i",
    ] {
        assert_eq!(used(text).1, 0, "{text}");
    }
}

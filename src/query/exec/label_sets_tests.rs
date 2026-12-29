//! Tests of the label sets of a statement (rmp #680): label tests give the
//! same rows from the sets and from the records, the records read for a label
//! alone stop growing with the tests, the read set of a serializable
//! transaction stays as it was, and nothing is held after the statement.

use rand::RngExt;
use rand::seq::IndexedRandom;

use super::label_sets::{BLOCK, PAID, TUNED};
use super::tests::support::{rows, rows_in, session};
use super::{ElementCache, Params, collect, profile, run};
use crate::catalog::DEFAULT_GRAPH_ID;
use crate::index::build::Phase;
use crate::index::{Entity, SchemaKind};
use crate::query::plan::Description;
use crate::storage::engine::Engine;
use crate::test_support::lpg_test;
use crate::tx::tests::{db, db_with_cap};
use crate::tx::{Isolation, Transaction};
use crate::types::Value;

/// Runs `f` with other values of [`PAID`] and [`ElementCache::SIZE`].
fn tuned<T>(paid: u32, records: usize, f: impl FnOnce() -> T) -> T {
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            TUNED.set(None);
        }
    }
    let _back = Back;
    TUNED.set(Some((paid, records)));
    f()
}

/// `[0, 1, …, n - 1]`.
fn list(n: usize) -> String {
    let l: Vec<String> = (0..n).map(|i| i.to_string()).collect();
    format!("[{}]", l.join(","))
}

/// The rows of `text` in `tx`, or its error; and the sets it held at its end.
fn outcome(tx: &mut Transaction, text: &str) -> (Result<Vec<Vec<Value>>, String>, usize) {
    let mut c = match run(text, tx, &session(), &Params::new()) {
        Ok(c) => c,
        Err(e) => return (Err(e.to_string()), 0),
    };
    let r = collect(&mut c, tx).map_err(|e| e.to_string());
    (r, c.st.label_sets.held().0)
}

/// Label expressions: `Z` is no label, and `T` an edge type too.
const TESTS: [&str; 14] = [
    "A", "!A", "B", "A&B", "A|B", "!(A|B)", "A&!B", "!A|C", "(A|B)&!C", "%", "!%", "Z", "!Z|A", "T",
];

/// What a statement does with the test `l`.
fn texts(l: &str) -> [String; 9] {
    [
        // Before, after and without a property of the same node.
        format!("MATCH (h:H)-[:E]->(n:{l}) RETURN h.i AS h, n"),
        format!("MATCH (h:H)-[:E]->(n:{l}) WHERE n.i > 20 RETURN h.i AS h, n"),
        format!("MATCH (h:H)-[:E]->(n:{l}) RETURN h.i AS h, n.i AS i"),
        format!(
            "MATCH (h:H)-[:E]->(n) WHERE n.i < 50 RETURN n NEXT FILTER n IS LABELED {l} RETURN n"
        ),
        format!(
            "MATCH (h:H)-[:E]->(n) RETURN h.i AS h, n, n IS LABELED {l} AS y, n IS NOT LABELED {l} AS o"
        ),
        // NULL, and an edge, of either kind.
        format!(
            "MATCH (h:H)-[:E]->(m) OPTIONAL MATCH (m)-[:E]->(n:C) RETURN m, n IS LABELED {l} AS y"
        ),
        format!(
            "MATCH (h:H)-[e]-(n) RETURN h.i AS h, n, e IS LABELED {l} AS y, n IS LABELED {l} AS o"
        ),
        format!("MATCH (h:H)~[e:U]~(n:{l}) RETURN h.i AS h, n"),
        format!("MATCH (h:H)-[:E]->(m:{l})-[:E]->(n:{l}) RETURN h.i AS h, m, n"),
    ]
}

/// Changes labels, deletes and creates nodes.
fn change(tx: &mut Transaction, rng: &mut rand::rngs::ChaCha8Rng) {
    let i = rng.random_range(0..90);
    for text in [
        format!("MATCH (n:A) WHERE n.i > {i} AND n.i < {i} + 9 REMOVE n:A"),
        format!("MATCH (n) WHERE n.i > {i} + 4 AND n.i < {i} + 12 SET n:B"),
        format!("MATCH (n:C) WHERE n.i > {i} - 9 AND n.i < {i} DETACH DELETE n"),
        format!("MATCH (h:H {{i: 1}}) INSERT (h)-[:E]->(:A&C {{i: {i}}})"),
    ] {
        rows_in(tx, &text, &Params::new()).unwrap_or_else(|e| panic!("{text}: {e}"));
    }
}

lpg_test! {
    /// Every statement gives the rows it gives without sets: for every label
    /// expression, with the changes of the own transaction, with commits after
    /// its snapshot, with a read set and without, and with little memory.
    fn the_sets_give_the_rows_of_the_records(ctx) {
        let mut rng = ctx.stream("graph");
        let mut held = 0;
        for cap in [64 << 20, 2 << 20] {
            let (_d, e) = db_with_cap(cap);
            rows(&e, "FOR i IN [0,1,2] INSERT (:H {i: i})");
            // Over more than one block of identifiers.
            for l in ["A", "B", "A&B", "C", "A&B&C", "T"] {
                rows(&e, &format!("FOR i IN {} INSERT (:{l} {{i: i}})", list(100)));
                rows(&e, &format!("FOR i IN {} INSERT (:Pad)", list(rng.random_range(1..1500))));
            }
            rows(&e, &format!("FOR i IN {} INSERT ({{i: i}})", list(20)));
            for (m, k) in [(2, 0), (3, 1), (5, 2)] {
                rows(&e, &format!(
                    "MATCH (h:H {{i: {k}}}), (n) WHERE MOD(n.i, {m}) = 0 INSERT (h)-[:E]->(n)"
                ));
                rows(&e, &format!(
                    "MATCH (h:H {{i: {k}}}), (n:B) WHERE MOD(n.i, {m}) = 1 INSERT (h)~[:U]~(n)"
                ));
            }
            rows(&e, "MATCH (a:A), (b:B) WHERE a.i = b.i AND a.i < 30 INSERT (a)-[:E]->(b)");
            rows(&e, "MATCH (h:H {i: 0}), (n:C) INSERT (h)-[:T]->(n)");
            for (isolation, auto, own) in [
                (Isolation::Serializable, true, false),
                (Isolation::Serializable, false, false),
                (Isolation::Snapshot, false, false),
                (Isolation::Snapshot, false, true),
            ] {
                let mut tx = e.begin(isolation).unwrap();
                if own {
                    change(&mut tx, &mut rng);
                }
                tx.auto_commit = auto;
                // What the snapshot does not see.
                let mut other = e.begin(Isolation::Snapshot).unwrap();
                if !own {
                    change(&mut other, &mut rng);
                    other.commit().unwrap();
                }
                for l in TESTS {
                    for text in texts(l) {
                        if rng.random_bool(0.5) {
                            continue;
                        }
                        let paid = *[1, 1, 3, 20].choose(&mut rng).unwrap();
                        let records = *[1, 2, 30].choose(&mut rng).unwrap();
                        let quota = *[None, None, Some(0), Some(700), Some(3000)].choose(&mut rng).unwrap();
                        *e.core().spill_quota_override.lock().unwrap() = quota;
                        let (want, none) = tuned(u32::MAX, records, || outcome(&mut tx, &text));
                        let (got, sets) = tuned(paid, records, || outcome(&mut tx, &text));
                        *e.core().spill_quota_override.lock().unwrap() = None;
                        assert_eq!(got, want, "{text}: {isolation:?} {auto} {own} {quota:?}");
                        assert!(want.is_ok(), "{text}: {want:?}");
                        assert_eq!(none, 0);
                        if own || isolation == Isolation::Serializable && !auto {
                            assert_eq!(sets, 0, "{text}: {isolation:?} {own}");
                        }
                        held += sets;
                    }
                }
            }
        }
        assert!(held > 100, "{held} sets in all statements");
    }
}

/// `n` nodes `B` that a node `H` has an edge `E` to, one in ten a `C` too: the
/// one with the last identifier of the first block among them.
fn star(n: usize) -> (tempfile::TempDir, Engine) {
    let (d, e) = db();
    rows(&e, &format!("FOR i IN {} INSERT (:B {{i: i}})", list(n)));
    rows(&e, "MATCH (b:B) WHERE MOD(b.i, 10) = 5 SET b:C");
    rows(&e, "INSERT (:H {i: 0})");
    rows(&e, "MATCH (h:H), (b:B) INSERT (h)-[:E]->(b)");
    (d, e)
}

/// The entries that the operators of `d` read.
fn entries(d: &Description) -> u64 {
    let own = d.profile.as_ref().map_or(0, |p| p.entries_read);
    own + d.children.iter().map(entries).sum::<u64>()
}

/// The entries that the statement `q` reads, the sets it holds at its end and
/// the bytes charged for them.
fn reads(e: &Engine, q: &str) -> (u64, (usize, u64)) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.auto_commit = true;
    let before = tx.memory_held();
    let mut c = profile(q, &mut tx, &session(), &Params::new()).unwrap();
    collect(&mut c, &mut tx).unwrap();
    let n = entries(&c.profile().unwrap());
    let held = c.st.label_sets.held();
    assert!(tx.memory_held() >= before + held.1);
    drop(c);
    assert_eq!(tx.memory_held(), before);
    tx.commit().unwrap();
    (n, held)
}

/// With the constants of the product: a statement that reads fewer records than
/// the cache holds counts nothing; one that tests more nodes builds a set per
/// block, and later tests of the same nodes read nothing.
#[test]
fn a_block_is_read_once_its_records_have_paid_for_it() {
    const N: usize = 3 * ElementCache::SIZE;
    let (_d, e) = star(N);
    let q = |runs: usize, n: usize| {
        format!(
            "FOR r IN {} MATCH (h:H)-[:E]->(c:C) RETURN r, c NEXT FILTER r < {n} RETURN COUNT(*) AS n",
            list(runs)
        )
    };
    // The nodes are the first elements: their identifiers are contiguous. The
    // records of the last block are still in the cache.
    let blocks = N / BLOCK as usize;
    let (two, held) = reads(&e, &q(2, 2));
    assert!(held.0 >= blocks - 1 && held.0 <= blocks + 1, "{held:?}");
    let (many, _) = reads(&e, &q(5, 5));
    // Each further run reads the edges alone.
    let edges = N as u64;
    assert!(many - two <= 3 * (edges + 10), "{two}, {many}");
    // Without sets each of the five runs reads each node.
    let off = tuned(u32::MAX, ElementCache::SIZE, || reads(&e, &q(5, 5)).0);
    assert!(off >= 10 * edges, "{off}");
    // The records of the first run, and the entries of the index.
    let first = edges + blocks as u64 * u64::from(PAID) + edges / 10;
    assert!(two <= 2 * edges + first + 100, "{two}");

    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let last = "MATCH (b:C {i: 4095}) RETURN b";
    let last = rows_in(&mut tx, last, &Params::new()).unwrap();
    assert_eq!(last, [[Value::Node(BLOCK - 1)]]);
    let (r, sets) = outcome(&mut tx, &q(5, 5));
    let n = 5 * (0..N).filter(|i| i % 10 == 5).count();
    assert!(r.unwrap() == [[Value::Int(n as i64)]] && sets > 0);
    tx.abort();

    let (_d, e) = star(ElementCache::SIZE - 100);
    assert_eq!(reads(&e, &q(5, 5)).1, (0, 0));
}

/// A record whose properties are read, in the same filter or later, does not
/// pay for a set; those of the nodes that the label rejects do.
#[test]
fn a_record_read_for_a_property_does_not_pay() {
    let (_d, e) = star(2_000);
    let sets = |q: &str| tuned(1, 1_100, || reads(&e, q).1);
    for q in [
        "MATCH (h:H)-[:E]->(b:B) WHERE b.i >= 0 RETURN COUNT(*) AS n",
        "MATCH (h:H)-[:E]->(b:B) RETURN SUM(b.i) AS n",
    ] {
        assert_eq!(sets(q), (0, 0), "{q}");
    }
    for q in [
        "MATCH (h:H)-[:E]->(b:B) RETURN COUNT(*) AS n",
        "MATCH (h:H)-[:E]->(c:C) WHERE c.i >= 0 RETURN COUNT(*) AS n",
    ] {
        assert!(sets(q).0 > 0, "{q}");
    }
}

/// Counts and sets are charged, and given back when an operator is refused
/// memory. After a refusal nothing is added until then, and while memory is
/// short no set is read.
#[test]
fn the_sets_are_charged_and_given_back() {
    let (_d, e) = star(1_000);
    let quota = |q| *e.core().spill_quota_override.lock().unwrap() = q;
    let q = "MATCH (h:H)-[:E]->(c:C) RETURN c";
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = run(q, &mut tx, &session(), &Params::new()).unwrap();
    let got = tuned(1, 1, || collect(&mut c, &mut tx)).unwrap();
    assert_eq!(got.len(), 100);
    let (sets, bytes) = c.st.label_sets.held();
    assert!(sets > 0 && bytes >= sets as u64 * (120 + BLOCK / 8));
    let held = tx.memory_held();
    let mut cx = super::Cx {
        tx: &mut tx,
        st: &mut c.st,
    };
    assert!(cx.drop_elements());
    assert_eq!(cx.st.label_sets.held(), (0, 0));
    assert!(cx.tx.memory_held() <= held - bytes);

    quota(Some(0));
    cx.count_label_read(1, 5).unwrap();
    quota(None);
    cx.count_label_read(1, 5).unwrap();
    assert_eq!(cx.st.label_sets.held(), (0, 0));
    cx.st.label_sets.empty();
    cx.count_label_read(1, 5).unwrap();
    assert_eq!(cx.st.label_sets.held(), (0, 120));
    drop(c);

    let mut c = run(q, &mut tx, &session(), &Params::new()).unwrap();
    tx.memory_limit = Some(4 << 20);
    tx.operator_bytes
        .fetch_add(5 << 19, std::sync::atomic::Ordering::Relaxed);
    let got = tuned(1, 1, || collect(&mut c, &mut tx)).unwrap();
    assert_eq!((got.len(), c.st.label_sets.held().0), (100, 0));
    tx.operator_bytes
        .fetch_sub(5 << 19, std::sync::atomic::Ordering::Relaxed);
    drop(c);
}

/// A serializable transaction that tested labels conflicts with a change of a
/// node it tested, and not with one of a node of the same block that it did
/// not.
#[test]
fn the_read_set_is_that_of_the_records() {
    let (_d, e) = star(200);
    rows(&e, "INSERT (:B&C {i: 1000})");
    for (i, conflicts) in [(25, true), (1000, false)] {
        for change in ["REMOVE b:C", "SET b:D"] {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let q = "MATCH (h:H)-[:E]->(c:C) RETURN c";
            let (r, sets) = tuned(1, 1, || outcome(&mut tx, q));
            assert_eq!((r.unwrap().len(), sets), (20, 0));
            rows_in(&mut tx, "INSERT (:Z)", &Params::new()).unwrap();
            rows(&e, &format!("MATCH (b:B {{i: {i}}}) {change}"));
            assert_eq!(tx.commit().is_err(), conflicts, "{i} {change}");
            rows(&e, &format!("MATCH (b:B {{i: {i}}}) SET b:C REMOVE b:D"));
        }
    }
}

/// The records are read, and the rows are right, without a label index of the
/// nodes, with one that is still being built, and in a statement of two graphs.
#[test]
fn without_an_online_index_or_with_two_graphs_the_records_are_read() {
    let (_d, e) = star(300);
    let q = "MATCH (h:H)-[:E]->(c:C) RETURN COUNT(*) AS n";
    let two = "MATCH (h:H)-[:E]->(c:C) RETURN COUNT(*) AS n \
               NEXT USE g MATCH (h:H)-[:E]->(c:C) RETURN n, COUNT(*) AS m GROUP BY n";
    let ask = |tx: &mut Transaction, q: &str| {
        let (r, sets) = tuned(1, 1, || outcome(tx, q));
        (r.unwrap(), sets)
    };
    let now = |q: &str| {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        ask(&mut tx, q)
    };
    let n = |n| vec![vec![Value::Int(n)]];
    let (r, sets) = now(q);
    assert!(r == n(30) && sets > 0, "{r:?}, {sets}");

    rows(&e, "CREATE GRAPH g ANY");
    rows(
        &e,
        "USE g FOR i IN [1, 2, 3, 4] INSERT (:H)-[:E]->(:C), (:H)-[:E]->(:B)",
    );
    assert_eq!(now(two), (vec![vec![Value::Int(30), Value::Int(4)]], 0));

    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let index = tx
        .schema_defs(DEFAULT_GRAPH_ID)
        .unwrap()
        .into_iter()
        .find(|d| d.kind == SchemaKind::Lookup && d.entity == Entity::Node)
        .unwrap();
    assert!(tx.drop_schema(index.graph, index.id).unwrap());
    tx.commit().unwrap();
    assert_eq!(now(q), (n(30), 0));
    // And nothing is counted once that is known.
    assert_eq!(tuned(1, 1, || reads(&e, q)).1, (0, 0));

    // The build waits before its last step.
    let (reached, at) = std::sync::mpsc::channel();
    let (resume, go) = std::sync::mpsc::channel::<()>();
    let go = std::sync::Mutex::new(go);
    *e.core().builds.hook.lock().unwrap() = Some(std::sync::Arc::new(move |p| {
        if p == Phase::BeforeOnline {
            let _ = reached.send(());
            let _ = go.lock().unwrap().recv();
        }
    }));
    let id = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Lookup, Entity::Node, 0, &[])
        .unwrap();
    at.recv_timeout(crate::test_support::WAIT_BOUND).unwrap();
    // What the index being built holds only beside its tree.
    rows(&e, "MATCH (b:B) WHERE b.i = 1 SET b:C");
    assert_eq!(now(q), (n(31), 0));
    let mut old = e.begin(Isolation::Snapshot).unwrap();
    resume.send(()).unwrap();
    e.wait_index(id).unwrap();
    assert_eq!(ask(&mut old, q), (n(31), 0));
    let (r, sets) = now(q);
    assert!(r == n(31) && sets > 0, "{r:?}, {sets}");
}

/// Records too large for the cache count when they are read.
#[test]
fn a_record_that_the_cache_does_not_keep_pays_at_once() {
    let (_d, e) = db();
    let text = Value::String("x".repeat(ElementCache::MAX_RECORD_BYTES).into());
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    rows_in(
        &mut tx,
        "INSERT (h:H) NEXT FOR i IN [1, 2, 3, 4, 5, 6] MATCH (h:H) INSERT (h)-[:E]->(:B {t: $t})",
        &Params::from([("t".to_owned(), text)]),
    )
    .unwrap();
    tx.commit().unwrap();
    let q = "MATCH (h:H)-[:E]->(b:B) RETURN COUNT(*) AS n";
    let (_, held) = tuned(3, ElementCache::SIZE, || reads(&e, q));
    assert!(held.0 > 0, "{held:?}");
}

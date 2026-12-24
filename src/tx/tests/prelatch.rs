//! The commit's pre-latch phase (TS-16 Pre-latch phase, design D8,
//! rmp #85): derivation before the commit latch, validated under it.

use std::sync::Mutex as StdMutex;
use std::sync::atomic::Ordering;

use rand::RngExt;

use super::*;
use crate::catalog::stats::StatKey;
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::index::{Entity, SchemaKind};
use crate::storage::graph::degree::DEGREE_THRESHOLD;
use crate::storage::graph::{Graph, recount};
use crate::test_support::lpg_test;
use crate::types::Value;

fn graph(tx: &mut Transaction) -> Graph {
    tx.graph(DEFAULT_GRAPH_ID).unwrap()
}

/// Runs `f` once between the next commit's pre-latch phase and its latch,
/// on the committing thread, with a handle of `e`.
fn between_phases(e: &Engine, f: impl FnOnce(&Engine) + Send + 'static) {
    let h = Engine::handle(e.core_arc());
    *e.core().prelatch_hook.lock().unwrap() = Some(Box::new(move || f(&h)));
}

/// The statistics of `e` and an exact recount, after this scenario: a
/// transaction creates an edge from `x`, which it does not write; between
/// its pre-latch phase and its latch another commit adds a label to `x`.
/// With `ablate`, the pre-latch reads are not validated.
fn endpoint_label_change(ablate: bool) -> (bool, u64) {
    let (_d, e) = db();
    pause_gc(&e);
    let l1 = e.token(TokenKind::Label, "L1").unwrap();
    let l2 = e.token(TokenKind::Label, "L2").unwrap();
    let t = e.token(TokenKind::EdgeType, "T").unwrap();
    let (x, y) = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let x = tx.create_node(&g, &[l1], &[]).unwrap();
        let y = tx.create_node(&g, &[], &[]).unwrap();
        tx.commit().unwrap();
        (x, y)
    };
    let mut a = e.begin(Isolation::Snapshot).unwrap();
    let g = graph(&mut a);
    a.create_edge(&g, x, y, t, &[]).unwrap();
    between_phases(&e, move |h| {
        let mut b = h.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut b);
        b.add_label(&g, x, l2).unwrap();
        b.commit().unwrap();
    });
    e.core()
        .skip_prelatch_validation
        .store(ablate, Ordering::Relaxed);
    a.commit().unwrap();
    assert!(
        e.core().prelatch_hook.lock().unwrap().is_none(),
        "the hook ran"
    );
    let stats = e.core().catalog.stats().exact();
    let exact = recount(e.core(), &e.store()).unwrap();
    // The edge counted with the endpoint label L2 that the other commit
    // added between the phases.
    let with_l2 = StatKey::Edges {
        graph: g.id,
        label: l2,
        dir: crate::storage::graph::OUT,
        ty: t,
    };
    assert_eq!(
        exact.get(&with_l2).copied(),
        Some(1),
        "the recount sees the edge under L2"
    );
    (stats == exact, e.core().rederived.load(Ordering::Relaxed))
}

/// rmp #85 AC 1: a concurrent commit changes an endpoint label between the
/// pre-latch read and the latch; the validation detects it, the
/// derivation runs again under the latch, and the statistics equal the
/// exact recount, as the under-latch computation gives. With the
/// validation disabled (ablation), they are wrong.
#[test]
fn an_endpoint_label_changed_between_the_phases_is_detected() {
    assert_eq!(endpoint_label_change(false), (true, 1), "validated");
    let (exact, rederived) = endpoint_label_change(true);
    assert_eq!(rederived, 0, "ablated: nothing is derived again");
    assert!(
        !exact,
        "ablated: the statistics must differ from the recount"
    );
}

/// rmp #85 AC 2: a catalog change between the phases (an index created on
/// the label of the node the transaction changes) makes the derivation
/// run again under the latch, which records the change for the new
/// index's build; once built, the index holds the change.
#[test]
fn a_catalog_change_between_the_phases_derives_again() {
    let (_d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let n = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let n = tx.create_node(&g, &[l], &[(p, Value::Int(1))]).unwrap();
        tx.commit().unwrap();
        n
    };
    let mut a = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut a);
    a.set_property(&g, n, p, Value::Int(42)).unwrap();
    let index = std::sync::Arc::new(StdMutex::new(None));
    let got = index.clone();
    between_phases(&e, move |h| {
        let id = h
            .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
            .unwrap();
        *got.lock().unwrap() = Some(id);
    });
    a.commit().unwrap();
    assert_eq!(e.core().rederived.load(Ordering::Relaxed), 1);
    let id = index.lock().unwrap().expect("the hook ran");
    e.wait_index(id).unwrap();
    let p2 = e.check_integrity().unwrap();
    assert!(p2.is_empty(), "{p2:?}");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert_eq!(tx.index_scan(&g, id, b"", None).unwrap(), vec![n]);
    tx.commit().unwrap();
    assert_eq!(
        e.core().catalog.stats().exact(),
        recount(e.core(), &e.store()).unwrap()
    );
}

lpg_test! {
    /// rmp #85 AC 3: under concurrent writers that create and delete edges and
    /// add and remove labels on shared nodes, a dense one among them, the
    /// statistics equal the exact recount after the run, and the integrity
    /// check passes.
    fn statistics_equal_the_recount_under_concurrent_writers(ctx) {
        let seed = ctx.seed_text();
        let (_d, e) = db();
        let labels: Vec<u64> = (0..3)
            .map(|i| e.token(TokenKind::Label, &format!("L{i}")).unwrap())
            .collect();
        let types: Vec<u64> = (0..2)
            .map(|i| e.token(TokenKind::EdgeType, &format!("T{i}")).unwrap())
            .collect();
        let nodes: Vec<u64> = {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            let nodes: Vec<u64> = (0..16)
                .map(|i| tx.create_node(&g, &[labels[i % 3]], &[]).unwrap())
                .collect();
            // Node 0 is dense: it has degree entries.
            for i in 0..DEGREE_THRESHOLD {
                tx.create_edge(&g, nodes[0], nodes[1 + (i as usize % 15)], types[0], &[])
                    .unwrap();
            }
            tx.commit().unwrap();
            nodes
        };
        let edges = StdMutex::new(Vec::<u64>::new());
        let committed = std::sync::atomic::AtomicU64::new(0);
        std::thread::scope(|s| {
            for w in 0..4u64 {
                let (e, nodes, edges, committed, labels, types) =
                    (&e, &nodes, &edges, &committed, &labels, &types);
                let mut rng = ctx.stream(&format!("writer-{w}"));
                s.spawn(move || {
                    for _ in 0..40 {
                        let mut tx = e.begin(Isolation::Serializable).unwrap();
                        let g = graph(&mut tx);
                        let mut made = Vec::new();
                        let r = (|| -> Result<()> {
                            for _ in 0..rng.random_range(1..4) {
                                let n = nodes[rng.random_range(0..nodes.len())];
                                let l = labels[rng.random_range(0..labels.len())];
                                match rng.random_range(0..4) {
                                    0 => {
                                        let m = nodes[rng.random_range(0..nodes.len())];
                                        let ty = types[rng.random_range(0..types.len())];
                                        made.push(tx.create_edge(&g, n, m, ty, &[])?);
                                    }
                                    1 => {
                                        let id = edges.lock().unwrap().pop();
                                        if let Some(id) = id {
                                            tx.delete_edge(&g, id)?;
                                        }
                                    }
                                    2 => tx.add_label(&g, n, l)?,
                                    _ => tx.remove_label(&g, n, l)?,
                                }
                            }
                            Ok(())
                        })();
                        if r.is_ok() && tx.commit().is_ok() {
                            committed.fetch_add(1, Ordering::Relaxed);
                            edges.lock().unwrap().extend(made);
                        }
                    }
                });
            }
        });
        let p = e.check_integrity().unwrap();
        assert!(p.is_empty(), "seed {seed}: {p:?}");
        assert_eq!(
            e.core().catalog.stats().exact(),
            recount(e.core(), &e.store()).unwrap(),
            "seed {seed}: the statistics differ from a recount"
        );
        println!(
            "{} commits, {} derived again under the latch",
            committed.load(Ordering::Relaxed),
            e.core().rederived.load(Ordering::Relaxed)
        );
        assert!(committed.load(Ordering::Relaxed) > 0);
    }
}

/// rmp #85 AC 4: a commit whose inputs the pre-latch phase read, with no
/// commit between the phases, has no buffer pool miss while it holds the
/// commit latch, though its pages were evicted before it: a label change
/// of a node with edges (adjacency read for the statistics), an edge
/// creation, a property change (a version entry and its garbage entry)
/// and index entries.
#[test]
fn a_commit_whose_inputs_were_read_before_the_latch_misses_nothing_under_it() {
    let (d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let m = e.token(TokenKind::Label, "M").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let t = e.token(TokenKind::EdgeType, "T").unwrap();
    let (x, ys) = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let x = tx.create_node(&g, &[l], &[(p, Value::Int(0))]).unwrap();
        let ys: Vec<u64> = (0..20)
            .map(|_| tx.create_node(&g, &[], &[]).unwrap())
            .collect();
        for &y in &ys {
            tx.create_edge(&g, x, y, t, &[]).unwrap();
        }
        tx.commit().unwrap();
        (x, ys)
    };
    // A reopen empties the pool: the commit reads its pages from disk.
    drop(e);
    let e = reopen(d.path());
    pause_gc(&e);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    tx.add_label(&g, x, m).unwrap();
    tx.set_property(&g, ys[0], p, Value::Int(7)).unwrap();
    tx.create_edge(&g, ys[1], x, t, &[]).unwrap();
    let before = crate::storage::counters::current().misses;
    tx.commit().unwrap();
    let misses = crate::storage::counters::current().misses - before;
    assert_eq!(
        e.core().rederived.load(Ordering::Relaxed),
        0,
        "nothing changed"
    );
    assert!(
        misses > 0,
        "precondition: the pre-latch phase read from disk"
    );
    assert_eq!(
        e.core().latched_misses.load(Ordering::Relaxed),
        0,
        "pool misses under the latch ({misses} in the whole commit)"
    );
    assert_eq!(
        e.core().catalog.stats().exact(),
        recount(e.core(), &e.store()).unwrap()
    );
}

/// rmp #85, found by the `kill -9` suite: an index build's ONLINE commit
/// replays the side tree, whose records other commits add without write
/// keys, so it is derived under the latch. A node of the index's label
/// committed between the ONLINE commit's pre-latch phase and its latch is
/// in the index once it is ONLINE, and the integrity check, which compares
/// each index with the data, passes.
#[test]
fn a_side_record_committed_before_the_online_commit_s_latch_reaches_the_index() {
    use crate::index::build::{Hook, Phase};
    let (_d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        tx.create_node(&g, &[l], &[(p, Value::Int(1))]).unwrap();
        tx.commit().unwrap();
    }
    let late = std::sync::Arc::new(StdMutex::new(None));
    let (h, got) = (Engine::handle(e.core_arc()), late.clone());
    let hook: Hook = std::sync::Arc::new(move |phase| {
        if phase == Phase::BeforeOnline {
            let got = got.clone();
            between_phases(&h, move |h| {
                let mut b = h.begin(Isolation::Serializable).unwrap();
                let g = graph(&mut b);
                let n = b.create_node(&g, &[l], &[(p, Value::Int(2))]).unwrap();
                b.commit().unwrap();
                *got.lock().unwrap() = Some(n);
            });
        }
    });
    *e.core().builds.hook.lock().unwrap() = Some(hook);
    let id = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    e.wait_index(id).unwrap();
    let n = late
        .lock()
        .unwrap()
        .expect("the node was committed between the phases");
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert!(tx.index_scan(&g, id, b"", None).unwrap().contains(&n));
    tx.commit().unwrap();
}

/// A build of a range index on `(L, p)` of `e`, held before its ONLINE
/// commit: returns the index and a sender that lets the build go on.
fn build_held_before_online(e: &Engine, l: u64, p: u64) -> (u64, std::sync::mpsc::SyncSender<()>) {
    use crate::index::build::{Hook, Phase};
    let (reached_tx, reached) = std::sync::mpsc::sync_channel::<()>(1);
    let (go, go_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let go_rx = StdMutex::new(go_rx);
    let hook: Hook = std::sync::Arc::new(move |phase| {
        if phase == Phase::BeforeOnline {
            reached_tx.send(()).unwrap();
            go_rx.lock().unwrap().recv().unwrap();
        }
    });
    *e.core().builds.hook.lock().unwrap() = Some(hook);
    let id = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    reached.recv().unwrap();
    (id, go)
}

/// rmp #141: a serializable read-write transaction that read an index's
/// definition POPULATING, and whose snapshot precedes the build's ONLINE
/// commit, commits after it: the switch changes no data it read (TS-15
/// Write keys, TS-18 step 5). Before the fix it failed with 25N11.
#[test]
fn a_serializable_writer_that_read_an_index_populating_commits_after_its_online_switch() {
    let (_d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let n = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let n = tx.create_node(&g, &[l], &[(p, Value::Int(1))]).unwrap();
        tx.commit().unwrap();
        n
    };
    let (id, go) = build_held_before_online(&e, l, p);
    let mut a = e.begin(Isolation::Serializable).unwrap();
    let def = a.schema_def(DEFAULT_GRAPH_ID, id).unwrap().unwrap();
    assert_eq!(def.state, crate::index::State::Populating, "precondition");
    let g = graph(&mut a);
    a.set_property(&g, n, p, Value::Int(2)).unwrap();
    go.send(()).unwrap();
    e.wait_index(id).unwrap();
    let mut r = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(
        r.schema_def(DEFAULT_GRAPH_ID, id).unwrap().unwrap().state,
        crate::index::State::Online,
        "precondition: the switch committed after the writer's snapshot"
    );
    r.commit().unwrap();
    a.commit().unwrap();
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert_eq!(tx.index_scan(&g, id, b"", None).unwrap(), vec![n]);
    tx.commit().unwrap();
}

/// rmp #141: the ONLINE commit's write keys still reach pre-latch
/// validation. A writer derives its change before the latch while the
/// index is POPULATING, into the side tree; the ONLINE commit, which drops
/// the side tree, commits between its phases; the derivation runs again
/// under the latch and puts the change into the index itself.
#[test]
fn an_online_switch_between_the_phases_derives_again() {
    let (_d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        tx.create_node(&g, &[l], &[(p, Value::Int(1))]).unwrap();
        tx.commit().unwrap();
    }
    let (id, go) = build_held_before_online(&e, l, p);
    let mut a = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut a);
    let n = a.create_node(&g, &[l], &[(p, Value::Int(2))]).unwrap();
    // The derivations run again after the switch: the ONLINE commit
    // always derives under the latch, so it is counted before.
    let mid = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let seen = mid.clone();
    between_phases(&e, move |h| {
        go.send(()).unwrap();
        h.wait_index(id).unwrap();
        seen.store(
            h.core().rederived.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
    });
    a.commit().unwrap();
    assert!(
        e.core().prelatch_hook.lock().unwrap().is_none(),
        "the hook ran"
    );
    assert_eq!(
        e.core().rederived.load(Ordering::Relaxed) - mid.load(Ordering::Relaxed),
        1,
        "the writer derived again under the latch"
    );
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert!(tx.index_scan(&g, id, b"", None).unwrap().contains(&n));
    tx.commit().unwrap();
}

/// rmp #161: a serializable read-write transaction that read the graph's
/// index and constraint definitions, as the planner does for every query
/// (`Transaction::schema_defs`, `crate::query::plan::plan`), commits after
/// a concurrent index creation committed its POPULATING definition: the
/// creation changes no data it read (TS-15 Write keys, TS-18 step 1).
/// Its own change reaches the new index through the side tree.
#[test]
fn a_serializable_writer_that_read_the_definitions_commits_after_an_index_creation() {
    let (_d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let mut a = e.begin(Isolation::Serializable).unwrap();
    let before = a.schema_defs(DEFAULT_GRAPH_ID).unwrap();
    let id = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    assert!(before.iter().all(|d| d.id != id), "precondition");
    let g = graph(&mut a);
    let n = a.create_node(&g, &[l], &[(p, Value::Int(1))]).unwrap();
    a.commit()
        .unwrap_or_else(|x| panic!("the reader-writer failed with {x}"));
    e.wait_index(id).unwrap();
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert_eq!(tx.index_scan(&g, id, b"", None).unwrap(), vec![n]);
    tx.commit().unwrap();
}

/// A database with node `L {p: 1}` and an ONLINE range index on `(L, p)`.
fn indexed_db() -> (tempfile::TempDir, Engine, u64, u64, u64) {
    let (d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    tx.create_node(&g, &[l], &[(p, Value::Int(1))]).unwrap();
    tx.commit().unwrap();
    let id = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    e.wait_index(id).unwrap();
    (d, e, l, p, id)
}

/// Drops index `id` of the default graph in its own transaction.
fn drop_index(e: &Engine, id: u64) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.drop_schema(DEFAULT_GRAPH_ID, id).unwrap());
    tx.commit().unwrap();
}

/// rmp #169: a serializable read-write transaction that read the graph's
/// definitions, as the planner does for every query, and did not read the
/// index, commits after a concurrent drop of the index: the drop changes
/// no data it read (TS-15 Write keys, Index drop).
#[test]
fn a_serializable_writer_that_read_the_definitions_commits_after_an_index_drop() {
    let (_d, e, l, p, id) = indexed_db();
    let mut a = e.begin(Isolation::Serializable).unwrap();
    let before = a.schema_defs(DEFAULT_GRAPH_ID).unwrap();
    assert!(before.iter().any(|d| d.id == id), "precondition");
    drop_index(&e, id);
    let g = graph(&mut a);
    a.create_node(&g, &[l], &[(p, Value::Int(2))]).unwrap();
    a.commit()
        .unwrap_or_else(|x| panic!("the reader-writer failed with {x}"));
    let problems = e.check_integrity().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
}

/// rmp #169: a serializable transaction whose read used the index still
/// fails after a concurrent drop of it. Once the index is dropped, a
/// writer's insert into the range it scanned writes no key in the index
/// tree, so only the scan's point read of the tree's directory entry,
/// which the drop writes, keeps the phantom from being missed (TS-15
/// Directory read).
#[test]
fn a_serializable_writer_that_scanned_a_dropped_index_fails() {
    let (_d, e, l, p, id) = indexed_db();
    let mut a = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut a);
    assert_eq!(a.index_scan(&g, id, b"", None).unwrap().len(), 1);
    drop_index(&e, id);
    let mut c = e.begin(Isolation::Serializable).unwrap();
    let gc = graph(&mut c);
    c.create_node(&gc, &[l], &[(p, Value::Int(3))]).unwrap();
    c.commit().unwrap();
    a.create_node(&g, &[], &[]).unwrap();
    assert!(
        matches!(a.commit(), Err(crate::storage::error::Error::Serialization)),
        "the scan of the dropped index must fail validation"
    );
}

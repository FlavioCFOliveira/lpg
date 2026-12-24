//! Tests of the statistics (rmp #83): the `STATS_DELTA` items and their
//! replay, statistics after crashes at random points without a recount,
//! and the distinct-key job.

#![cfg(not(any(loom, shuttle)))]

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::*;
use crate::catalog::{
    DEFAULT_GRAPH_ID, DEFAULT_LOOKUP_IDS, DEFAULT_LOOKUP_TREES, DEFAULT_SCHEMA_ID, TokenKind,
};
use crate::storage::engine::{Engine, Tuning};
use crate::storage::error::Error as StorageError;
use crate::storage::fault::{Crash, FaultStorage};
use crate::storage::graph::{IN, OUT};
use crate::sync::Arc;
use crate::test_support::{OWNER, lpg_test};
use crate::tx::Isolation;
use crate::tx::tests::{db, pause_gc};

/// rmp #83 (TS-09 Records, TS-17): a delta of 600 statistics with drops
/// takes several `STATS_DELTA` bodies, each within the limit; replaying
/// them gives the delta and the drops back. A save marker discards what
/// came before it; the tree's S must equal the last marker's and lie below
/// every commit collected; malformed items are corruption.
#[test]
fn stats_delta_items_split_within_the_limit_and_replay_exactly() {
    let mut d = Delta::default();
    for i in 0..600u64 {
        d.add(
            StatKey::Edges {
                graph: 2,
                label: i,
                ty: 7,
                dir: (i % 2) as u8,
            },
            i as i64 - 300,
        );
    }
    d.add(StatKey::Nodes { graph: 9, label: 1 }, 4);
    d.add(StatKey::Updates { graph: 2, index: 3 }, 5);
    let bodies = records(&d, &[9], &[11]);
    assert!(bodies.len() >= 3, "{} bodies", bodies.len());
    assert!(bodies.iter().all(|b| b.len() <= STATS_ITEMS_MAX));
    let mut r = Replay::default();
    for b in &bodies {
        r.add(false, 5, b).unwrap();
    }
    assert_eq!(r.records(), bodies.len() as u64);
    assert_eq!(r.delta, d);
    assert_eq!(r.graphs, BTreeSet::from([9]));
    assert_eq!(r.indexes, BTreeSet::from([11]));
    // Applied to statistics at S 4: the drops remove graph 9's counts and
    // index 11's.
    let mut st = Stats {
        saved_ts: 4,
        ..Stats::default()
    };
    st.counts.insert(
        StatKey::Index {
            graph: 2,
            index: 11,
            distinct: false,
        },
        3,
    );
    let mut r2 = Replay::default();
    for b in &bodies {
        r2.add(false, 5, b).unwrap();
    }
    r2.apply(&mut st, 4).unwrap();
    assert!(
        st.counts
            .keys()
            .all(|k| k.graph() != 9 && k.index() != Some(11))
    );
    assert_eq!(st.get(&StatKey::Updates { graph: 2, index: 3 }), 5);
    // A marker at S 5 discards the commit at 5 and earlier.
    r.add(true, 5, &[]).unwrap();
    r.add(false, 6, &records(&Delta::default(), &[], &[3])[0])
        .unwrap();
    assert_eq!(r.records(), 1);
    let mut st = Stats {
        saved_ts: 5,
        ..Stats::default()
    };
    r.apply(&mut st, 0).unwrap();
    // Contradictions and damage.
    let mut r = Replay::default();
    r.add(true, 7, &[]).unwrap();
    assert!(matches!(
        r.add(false, 7, &[]),
        Err(StorageError::Corruption(_))
    ));
    let mut st = Stats {
        saved_ts: 6,
        ..Stats::default()
    };
    assert!(
        Replay {
            saved: Some(7),
            ..Replay::default()
        }
        .apply(&mut st, 6)
        .is_err()
    );
    let mut low = Replay::default();
    low.add(false, 6, &[]).unwrap();
    assert!(low.apply(&mut st, 6).is_err(), "a commit at S");
    // Without a marker, S is the timestamp of `CONTROL` (rmp #476).
    for (checkpoint, ok) in [(5, false), (6, true), (7, false)] {
        let r = Replay::default().apply(&mut st, checkpoint);
        assert_eq!(r.is_ok(), ok, "CONTROL at {checkpoint}: {r:?}");
    }
    let mut r = Replay::default();
    assert!(r.add(false, 9, b"Q").is_err(), "unknown item");
    assert!(r.add(false, 9, &bodies[0][..20]).is_err(), "truncated item");
    assert!(r.add(true, 9, b"N").is_err(), "a marker with items");
}

/// No periodic checkpoint or pass: the workload runs its own checkpoints.
fn tuning() -> Tuning {
    crate::tx::tests::tuning()
}

/// One step of the crash workload on graph `g` of `e`: node creates with
/// labels, edges (many at the dense node `hub`), label changes at `hub`
/// and at other nodes, edge and node deletes, and sometimes a checkpoint
/// or a graph created and dropped. Stops at the first error: the crash
/// point makes every later call fail.
fn crash_step(e: &Engine, rng: &mut ChaCha8Rng, hub: u64, l: &[u64], t: &[u64]) -> Result<()> {
    let mut tx = e.begin(Isolation::Serializable)?;
    let g = tx.graph(DEFAULT_GRAPH_ID)?;
    let mut nodes = Vec::new();
    tx.scan_prefix(g.nodes, b"", |k, _| {
        nodes.push(u64::from_be_bytes(k.try_into().unwrap()));
        true
    })?;
    for _ in 0..rng.random_range(1..12) {
        let pick = |rng: &mut ChaCha8Rng| nodes[rng.random_range(0..nodes.len())];
        match rng.random_range(0..10) {
            0 | 1 => {
                let ls: Vec<u64> = l.iter().copied().filter(|_| rng.random_bool(0.5)).collect();
                let n = tx.create_node(&g, &ls, &[])?;
                nodes.push(n);
            }
            2 | 3 => {
                let ty = t[rng.random_range(0..t.len())];
                for _ in 0..rng.random_range(1..80) {
                    let n = pick(rng);
                    if rng.random_bool(0.5) {
                        tx.create_edge(&g, hub, n, ty, &[])?;
                    } else {
                        tx.create_edge(&g, n, hub, ty, &[])?;
                    }
                }
            }
            4 => {
                let (a, b) = (pick(rng), pick(rng));
                tx.create_edge(&g, a, b, t[0], &[])?;
            }
            5 | 6 => {
                let n = if rng.random_bool(0.6) { hub } else { pick(rng) };
                let lab = l[rng.random_range(0..l.len())];
                if rng.random_bool(0.5) {
                    tx.add_label(&g, n, lab)?;
                } else {
                    tx.remove_label(&g, n, lab)?;
                }
            }
            7 => {
                let n = if rng.random_bool(0.5) { hub } else { pick(rng) };
                for a in tx.expand(&g, n, OUT, None)?.into_iter().take(5) {
                    tx.delete_edge(&g, a.edge)?;
                }
            }
            8 => {
                let n = pick(rng);
                if n != hub && nodes.len() > 4 {
                    tx.delete_node(&g, n, true)?;
                    nodes.retain(|x| *x != n);
                }
            }
            _ => {
                let n = pick(rng);
                tx.add_label(&g, n, l[0])?;
                if rng.random_bool(0.5) {
                    for a in tx.expand(&g, n, IN, None)?.into_iter().take(3) {
                        tx.delete_edge(&g, a.edge)?;
                    }
                }
            }
        }
    }
    if rng.random_range(0..6) == 0 {
        tx.abort();
    } else {
        tx.commit()?;
    }
    match rng.random_range(0..8) {
        0 => {
            e.checkpoint()?;
        }
        1 => {
            let name = format!("x{}", rng.random::<u32>());
            let mut tx = e.begin(Isolation::Serializable)?;
            let id = tx.create_graph(DEFAULT_SCHEMA_ID, &name, OWNER, None)?;
            let og = tx.graph(id)?;
            let a = tx.create_node(&og, &l[..1], &[])?;
            tx.create_edge(&og, a, a, t[0], &[])?;
            tx.commit()?;
            if rng.random_bool(0.5) {
                let mut tx = e.begin(Isolation::Serializable)?;
                tx.drop_object(DEFAULT_SCHEMA_ID, &name)?;
                tx.commit()?;
            }
        }
        _ => {}
    }
    Ok(())
}

lpg_test! {
    /// rmp #83 AC 1 (TS-17, TS-13 step 7, FR-REC-001): after crashes at random
    /// points, the statistics after open equal an exact recount, and open
    /// performs no recount (`Core::recounts` stays 0 until the test's own
    /// recount). One database lives through every crash, so the statistics
    /// replayed by one open are the base of the next: each iteration runs the
    /// workload with a crash after a random number of crash-point calls
    /// (`write_at`, `sync_data`, `sync_dir`, `rename`, `create`, `remove`,
    /// [`FaultStorage::crash_after`]), sometimes during a checkpoint, then a
    /// crash that drops, keeps a random part of, or tears the unsynced writes.
    /// The integrity check, degree entries included, passes after each open.
    /// Runs on persistent storage when `LPG_LAB_EXT4` is set, with more
    /// iterations.
    fn after_crashes_at_random_points_open_restores_exact_statistics_without_a_recount(ctx) {
        let seed = ctx.seed_text();
        let lab = std::env::var_os("LPG_LAB_EXT4").is_some();
        for dir in crate::test_support::test_dirs() {
            // The same stream in each directory, as one seed was before.
            let mut rng = ctx.stream("workload");
            let f = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
            if dir.path().starts_with(crate::test_support::GRAPH_DIR) {
                f.skip_device_sync();
            }
            let sink = || Arc::new(crate::obs::recording::RecordingSink::default());
            let cap = crate::tx::tests::CAP;
            let e = Engine::create_tuned(dir.path(), f.clone(), cap, OWNER, sink(), tuning()).unwrap();
            let l: Vec<u64> = (0..3)
                .map(|i| e.token(TokenKind::Label, &format!("L{i}")).unwrap())
                .collect();
            let t: Vec<u64> = (0..2)
                .map(|i| e.token(TokenKind::EdgeType, &format!("T{i}")).unwrap())
                .collect();
            let hub = {
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
                let hub = tx.create_node(&g, &l[..1], &[]).unwrap();
                for _ in 0..8 {
                    tx.create_node(&g, &l[1..2], &[]).unwrap();
                }
                tx.commit().unwrap();
                hub
            };
            e.close().unwrap();
            let (mut replayed, mut dense) = (0, false);
            let iterations = if lab { 40 } else { 16 };
            for i in 0..iterations {
                let e = Engine::open_tuned(dir.path(), f.clone(), cap, sink(), tuning()).unwrap();
                assert_eq!(
                    e.core().recounts.load(Ordering::Relaxed),
                    0,
                    "seed {seed} iteration {i}: open recounted"
                );
                replayed += e.recovered().stats_records;
                let p = e.check_integrity().unwrap();
                assert!(p.is_empty(), "seed {seed} iteration {i}: {p:?}");
                assert_eq!(
                    e.core().catalog.stats().exact(),
                    crate::storage::graph::recount(e.core(), &e.store()).unwrap(),
                    "seed {seed} iteration {i}: the statistics differ from a recount"
                );
                dense |= !crate::storage::graph::degree::entries(
                    &e.store(),
                    e.store()
                        .tree(crate::catalog::DEFAULT_DEGREE_TREE)
                        .unwrap()
                        .unwrap(),
                    hub,
                )
                .unwrap()
                .is_empty();
                let k = rng.random_range(1..400);
                f.crash_after(k);
                for steps in 0..30 {
                    if let Err(err) = crash_step(&e, &mut rng, hub, &l, &t) {
                        eprintln!("iteration {i}: k {k}, {steps} steps, then {err:?}");
                        break;
                    }
                }
                drop(e);
                let mode = match rng.random_range(0..3) {
                    0 => Crash::DropAll,
                    1 => Crash::KeepRandom { seed: rng.random() },
                    _ => Crash::Tear { seed: rng.random() },
                };
                f.crash(mode).unwrap();
            }
            let e = Engine::open_tuned(dir.path(), f.clone(), cap, sink(), tuning()).unwrap();
            assert_eq!(e.core().recounts.load(Ordering::Relaxed), 0);
            assert_eq!(
                e.core().catalog.stats().exact(),
                crate::storage::graph::recount(e.core(), &e.store()).unwrap()
            );
            assert!(e.check_integrity().unwrap().is_empty());
            eprintln!(
                "{}: {iterations} crashes, {replayed} STATS_DELTA records replayed, hub dense: {dense}",
                dir.path().display()
            );
            assert!(replayed > 0, "precondition: opens replayed records");
            assert!(dense, "precondition: the hub became dense");
            e.close().unwrap();
        }
    }
}

/// rmp #83 AC 5 (TS-17 Distinct keys): the job's count equals an exact
/// count at its snapshot. A snapshot sees nodes with two distinct labels;
/// commits after it add two more labels; counted at that snapshot, the
/// node-label lookup index has 2 distinct keys, which an exact count of
/// the prefixes the snapshot reads confirms, while the latest state has 4.
/// The recount then records 4 and clears the update counter.
#[test]
fn the_distinct_key_count_equals_an_exact_count_at_its_snapshot() {
    let (_d, e) = db();
    pause_gc(&e);
    let l: Vec<u64> = (0..4)
        .map(|i| e.token(TokenKind::Label, &format!("L{i}")).unwrap())
        .collect();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    for i in 0..30 {
        tx.create_node(&g, &[l[i % 2]], &[]).unwrap();
    }
    tx.commit().unwrap();
    let mut snap = e.begin(Isolation::Snapshot).unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for i in 0..30 {
        tx.create_node(&g, &[l[2 + i % 2], l[0]], &[]).unwrap();
    }
    tx.commit().unwrap();
    let tree = DEFAULT_LOOKUP_TREES[0];
    let n = crate::index::count_distinct(&mut snap, tree).unwrap();
    let t = snap.tree(tree).unwrap();
    let mut seen = BTreeSet::new();
    snap.scan_prefix(t, b"", |k, _| {
        seen.insert(crate::index::prefix_of(k).to_vec());
        true
    })
    .unwrap();
    snap.abort();
    assert_eq!(n, 2);
    assert_eq!(n, seen.len() as u64);
    let latest = crate::index::count(&e.store(), e.store().tree(tree).unwrap().unwrap()).unwrap();
    assert_eq!(latest, (90, 4));
    let (graph, index) = (DEFAULT_GRAPH_ID, DEFAULT_LOOKUP_IDS[0]);
    let updates = StatKey::Updates { graph, index };
    let distinct = StatKey::Index {
        graph,
        index,
        distinct: true,
    };
    assert_eq!(e.core().catalog.stats().get(&updates), 90);
    assert!(e.refresh_distinct().unwrap() >= 1);
    let st = e.core().catalog.stats();
    assert_eq!(st.get(&distinct), 4);
    assert_eq!(st.get(&updates), 0);
}

/// rmp #83 (TS-17 Distinct keys): the job runs on its own once an index's
/// update counter exceeds 50 plus a tenth of its entries: commits that
/// add 60 nodes with one label wake the collector's thread, which recounts
/// the node-label lookup index. The threshold is PostgreSQL's.
#[test]
fn the_collector_thread_recounts_distinct_keys_past_the_threshold() {
    assert!(!distinct_due(50, 0));
    assert!(distinct_due(51, 0));
    assert!(!distinct_due(150, 1000));
    assert!(distinct_due(151, 1000));
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let (graph, index) = (DEFAULT_GRAPH_ID, DEFAULT_LOOKUP_IDS[0]);
    let distinct = StatKey::Index {
        graph,
        index,
        distinct: true,
    };
    let updates = StatKey::Updates { graph, index };
    for _ in 0..3 {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        for _ in 0..20 {
            tx.create_node(&g, &[l], &[]).unwrap();
        }
        tx.commit().unwrap();
    }
    crate::test_support::wait_until("the job recounts the lookup index", || {
        let st = e.core().catalog.stats();
        st.get(&updates) < 56
    });
    assert_eq!(e.core().catalog.stats().get(&distinct), 1);
}

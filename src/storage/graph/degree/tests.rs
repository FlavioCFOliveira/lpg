//! Tests of the degree tree (rmp #83): entries at the threshold, label
//! changes on a node of degree 10⁶, re-apply and recovery, and the
//! integrity check.

#![cfg(not(any(loom, shuttle)))]

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use super::*;
use crate::catalog::stats::StatKey;
use crate::catalog::{DEFAULT_DEGREE_TREE, DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, TokenKind};
use crate::storage::btree::Write;
use crate::storage::engine::Engine;
use crate::storage::graph::{IN, OUT, UND};
use crate::sync::Arc;
use crate::test_support::OWNER;
use crate::tx::Isolation;
use crate::tx::commit::Ids;
use crate::tx::tests::{db, reopen};

const T: u64 = DEGREE_THRESHOLD;

fn entries_in(e: &Engine, tree: u64, node: u64) -> Entries {
    let store = e.store();
    let t = store.tree(tree).unwrap().unwrap();
    entries(&store, t, node).unwrap()
}

fn entries_of(e: &Engine, node: u64) -> Entries {
    entries_in(e, DEFAULT_DEGREE_TREE, node)
}

fn intact(e: &Engine, what: &str) {
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{what}: {p:?}");
}

fn exact(e: &Engine, what: &str) {
    assert_eq!(
        e.core().catalog.stats().exact(),
        crate::storage::graph::recount(e.core(), &e.store()).unwrap(),
        "{what}"
    );
}

/// rmp #83 AC 3 (TS-17 Degree tree): a node below the threshold has no
/// degree entries; the commit that brings it to the threshold writes them
/// with the exact counts per direction and type and its timestamp; later
/// edge commits move them, below the threshold too; a node that reaches
/// the threshold in the commit that creates it, and one in a graph created
/// by the same commit, get them at once; a detach delete removes them; a
/// crash keeps them. The integrity check and an exact recount pass at each
/// step.
#[test]
fn a_node_crossing_the_threshold_gets_exact_degree_entries() {
    let (d, e) = db();
    let lab = e.token(TokenKind::Label, "L").unwrap();
    let a = e.token(TokenKind::EdgeType, "A").unwrap();
    let b = e.token(TokenKind::EdgeType, "B").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let hub = tx.create_node(&g, &[lab], &[]).unwrap();
    let mut outs = Vec::new();
    for i in 0..T - 1 {
        let n = tx.create_node(&g, &[], &[]).unwrap();
        if i % 2 == 0 {
            outs.push(tx.create_edge(&g, hub, n, a, &[]).unwrap());
        } else {
            tx.create_edge(&g, n, hub, b, &[]).unwrap();
        }
    }
    tx.commit().unwrap();
    assert!(entries_of(&e, hub).is_empty(), "below the threshold");
    intact(&e, "below");
    let (out_n, in_n) = (outs.len() as u64, T - 1 - outs.len() as u64);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let n = tx.create_node(&g, &[], &[]).unwrap();
    outs.push(tx.create_edge(&g, hub, n, a, &[]).unwrap());
    let ts = tx.commit().unwrap().unwrap();
    assert_eq!(
        entries_of(&e, hub),
        BTreeMap::from([((OUT, a), (out_n + 1, ts)), ((IN, b), (in_n, ts))]),
        "at the threshold"
    );
    assert!(entries_of(&e, n).is_empty(), "a sparse endpoint");
    intact(&e, "crossed");
    exact(&e, "crossed");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for &id in &outs[..10] {
        assert!(tx.delete_edge(&g, id).unwrap());
    }
    let ts2 = tx.commit().unwrap().unwrap();
    assert_eq!(
        entries_of(&e, hub),
        BTreeMap::from([((OUT, a), (out_n + 1 - 10, ts2)), ((IN, b), (in_n, ts))]),
        "below the threshold again, the entries stay"
    );
    intact(&e, "deleted");
    // A self-loop counts once in each direction.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.create_edge(&g, hub, hub, b, &[]).unwrap();
    let ts3 = tx.commit().unwrap().unwrap();
    let got = entries_of(&e, hub);
    assert_eq!(got[&(OUT, b)], (1, ts3));
    assert_eq!(got[&(IN, b)], (in_n + 1, ts3));
    intact(&e, "self-loop");
    // A node that reaches the threshold in the commit that creates it.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let hub2 = tx.create_node(&g, &[], &[]).unwrap();
    for _ in 0..T {
        let n = tx.create_node(&g, &[], &[]).unwrap();
        tx.create_edge(&g, n, hub2, b, &[]).unwrap();
    }
    let ts4 = tx.commit().unwrap().unwrap();
    assert_eq!(entries_of(&e, hub2), BTreeMap::from([((IN, b), (T, ts4))]));
    // A graph created by the commit that makes a node dense.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let gid = tx
        .create_graph(DEFAULT_SCHEMA_ID, "other", OWNER, None)
        .unwrap();
    let og = tx.graph(gid).unwrap();
    let hub3 = tx.create_node(&og, &[], &[]).unwrap();
    for _ in 0..T {
        let n = tx.create_node(&og, &[], &[]).unwrap();
        tx.create_edge(&og, hub3, n, a, &[]).unwrap();
    }
    let ts5 = tx.commit().unwrap().unwrap();
    assert_eq!(
        entries_in(&e, og.degree, hub3),
        BTreeMap::from([((OUT, a), (T, ts5))])
    );
    intact(&e, "new graph");
    exact(&e, "new graph");
    // A detach delete removes the node's entries.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.delete_node(&g, hub, true).unwrap());
    tx.commit().unwrap();
    assert!(entries_of(&e, hub).is_empty(), "the deleted node's entries");
    intact(&e, "detach delete");
    exact(&e, "detach delete");
    let want = entries_of(&e, hub2);
    drop(e);
    let e = reopen(d.path());
    assert_eq!(entries_of(&e, hub2), want, "after a crash");
    intact(&e, "reopened");
    exact(&e, "reopened");
}

/// rmp #577: an undirected edge counts once at each end, in the direction
/// `UND`, and an undirected self-loop once; directed and undirected edges
/// together bring a node to the threshold. A label change moves the counts of
/// all three directions, a crash replays them, and both the recount and the
/// integrity check agree at each step.
#[test]
fn undirected_edges_count_in_their_own_direction() {
    let (d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let a = e.token(TokenKind::EdgeType, "A").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    // Lower and higher than the leaves: the hub is each end of the record.
    let low = tx.create_node(&g, &[], &[]).unwrap();
    let leaves: Vec<u64> = (0..T)
        .map(|_| tx.create_node(&g, &[], &[]).unwrap())
        .collect();
    let high = tx.create_node(&g, &[], &[]).unwrap();
    let mut und = 0;
    // One entry short of the threshold.
    for (i, &n) in leaves.iter().enumerate().skip(1) {
        for hub in [low, high] {
            if i % 4 == 0 {
                tx.create_edge(&g, hub, n, a, &[]).unwrap();
            } else {
                tx.create_undirected_edge(&g, hub, n, a, &[]).unwrap();
                und += u64::from(hub == low);
            }
        }
    }
    tx.commit().unwrap();
    assert!(entries_of(&e, low).is_empty() && entries_of(&e, high).is_empty());
    intact(&e, "below the threshold");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let loops = [low, high].map(|n| tx.create_undirected_edge(&g, n, n, a, &[]).unwrap());
    let ts = tx.commit().unwrap().unwrap();
    let out = T - 1 - und;
    for hub in [low, high] {
        let want = BTreeMap::from([((OUT, a), (out, ts)), ((UND, a), (und + 1, ts))]);
        assert_eq!(entries_of(&e, hub), want, "at the threshold");
    }
    intact(&e, "at the threshold");
    exact(&e, "at the threshold");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.add_label(&g, high, l).unwrap();
    tx.commit().unwrap();
    let counts = |e: &Engine| {
        [OUT, IN, UND].map(|dir| {
            e.core().catalog.stats().get(&StatKey::Edges {
                graph: DEFAULT_GRAPH_ID,
                label: l,
                ty: a,
                dir,
            })
        })
    };
    assert_eq!(counts(&e), [out, 0, und + 1], "the label's edges");
    exact(&e, "after the label");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.delete_edge(&g, loops[1]).unwrap());
    let ts = tx.commit().unwrap().unwrap();
    assert_eq!(entries_of(&e, high)[&(UND, a)], (und, ts));
    let want = [low, high].map(|n| entries_of(&e, n));
    drop(e);
    let e = reopen(d.path());
    assert_eq!(
        [low, high].map(|n| entries_of(&e, n)),
        want,
        "after a crash"
    );
    assert_eq!(counts(&e), [out, 0, und]);
    intact(&e, "reopened");
    exact(&e, "reopened");
}

/// A star of 10⁶ edges from node `h` to `n0`..`n999`, for the fast load.
struct Star;

const STAR_EDGES: u64 = 1_000_000;
const STAR_LEAVES: u64 = 1_000;

impl crate::ops::bulk::model::Source for Star {
    fn nodes(
        &mut self,
        f: &mut crate::ops::bulk::model::Sink<'_, crate::ops::bulk::model::NodeIn>,
    ) -> std::result::Result<(), crate::Error> {
        use crate::ops::bulk::model::{NodeIn, Pos};
        let file: Arc<str> = Arc::from("star");
        for i in 0..=STAR_LEAVES {
            let (id, labels) = if i == STAR_LEAVES {
                ("h".to_owned(), vec!["Hub".to_owned()])
            } else {
                (format!("n{i}"), Vec::new())
            };
            f(Ok(&NodeIn {
                file: file.clone(),
                pos: Pos::Ordinal(1, i + 1),
                id: Some(id),
                space: String::new(),
                labels,
                props: Vec::new(),
            }))?;
        }
        Ok(())
    }

    fn edges(
        &mut self,
        f: &mut crate::ops::bulk::model::Sink<'_, crate::ops::bulk::model::EdgeIn>,
    ) -> std::result::Result<(), crate::Error> {
        use crate::ops::bulk::model::{EdgeIn, Pos};
        let file: Arc<str> = Arc::from("star");
        for i in 0..STAR_EDGES {
            f(Ok(&EdgeIn {
                file: file.clone(),
                pos: Pos::Ordinal(1, i + 1),
                id: None,
                start: (String::new(), "h".into()),
                end: (String::new(), format!("n{}", i % STAR_LEAVES)),
                ty: "T".into(),
                directed: true,
                props: Vec::new(),
            }))?;
        }
        Ok(())
    }
}

/// rmp #83 AC 2 (TS-17 Label changes, design D7): a label added to a node
/// of degree 10⁶ reads only its degree entries (one: OUT of type `T`),
/// counted by the statistics' read counter, and moves 10⁶ edges to the
/// label's edge count. The fast load wrote the degree entries of every
/// node at or above the threshold (the hub and its 1 000 neighbours, of
/// degree 1 000 each), which the integrity check verifies, with the
/// statistics against an exact recount.
#[test]
fn a_label_change_on_a_node_of_degree_a_million_reads_only_its_degree_entries() {
    use crate::ops::bulk::OnInvalid;
    use crate::ops::bulk::model::Report;
    let (d, e) = crate::tx::tests::db_with_cap(256 << 20);
    let storage = e.core().storage.clone();
    let mut report = Report::create(&*storage, d.path(), "report", OnInvalid::Abort).unwrap();
    let loaded = crate::ops::bulk::fast::load(&e, DEFAULT_GRAPH_ID, &mut Star, &mut report, 1);
    report.commit().unwrap();
    assert_eq!(loaded.unwrap(), (STAR_LEAVES + 1, STAR_EDGES));
    let hub_label = e.token(TokenKind::Label, "Hub").unwrap();
    let ty = e.token(TokenKind::EdgeType, "T").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut hub = None;
    tx.scan_prefix(g.nodes, b"", |k, v| {
        if crate::types::record::decode_labels(v).unwrap() == [hub_label] {
            hub = crate::storage::graph::element_of(k);
        }
        true
    })
    .unwrap();
    let hub = hub.unwrap();
    tx.abort();
    let dense = entries_of(&e, hub);
    assert_eq!(dense, BTreeMap::from([((OUT, ty), (STAR_EDGES, 0))]));
    let l = e.token(TokenKind::Label, "L").unwrap();
    let reads = || e.core().label_change_reads.load(Ordering::Relaxed);
    let before = reads();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.add_label(&g, hub, l).unwrap();
    tx.commit().unwrap();
    let read = reads() - before;
    eprintln!("label change at a node of degree {STAR_EDGES}: {read} entries read");
    assert_eq!(read, dense.len() as u64, "only the degree entries");
    let key = StatKey::Edges {
        graph: DEFAULT_GRAPH_ID,
        label: l,
        ty,
        dir: OUT,
    };
    assert_eq!(e.core().catalog.stats().get(&key), STAR_EDGES);
    intact(&e, "star");
    exact(&e, "star");
}

/// rmp #83 AC 4 (TS-16 Re-apply): a degree delta applies to an entry only
/// if the entry's last commit timestamp is below the commit's, so applying
/// it twice counts it once; a count never goes below zero.
#[test]
fn a_degree_delta_applied_twice_counts_once() {
    assert_eq!(reapply((5, 10), 1, 11), Some((6, 11)));
    assert_eq!(reapply((6, 11), 1, 11), None, "the same commit again");
    assert_eq!(reapply((6, 11), 1, 9), None, "an older commit");
    assert_eq!(reapply((6, 11), -2, 12), Some((4, 12)));
    assert_eq!(reapply((0, 3), -1, 4), Some((0, 4)));
    let (k, v) = (key(7, IN, 9), value(3, 4));
    assert_eq!(decode_key(&k), Some((7, IN, 9)));
    assert_eq!(decode_value(&v), Some((3, 4)));
    assert_eq!(decode_key(&k[..16]), None);
    assert_eq!(decode_value(&v[..15]), None);
}

/// rmp #83 AC 4 (TS-13 step 6): recovery replays degree changes
/// idempotently. Edge commits at a dense node reach the data file, synced,
/// while `CONTROL` keeps the old redo point; after a crash, redo runs over
/// pages that already hold every change, and the degree entries still
/// equal the adjacency counts, with the statistics exact and no recount.
/// Runs on persistent storage when `LPG_LAB_EXT4` is set.
#[test]
fn recovery_replays_degree_changes_over_written_pages_once() {
    use crate::storage::fault::{Crash, FaultStorage};
    for dir in crate::test_support::test_dirs() {
        let f = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
        if dir.path().starts_with(crate::test_support::GRAPH_DIR) {
            f.skip_device_sync();
        }
        let tuning = crate::tx::tests::tuning();
        let sink = || Arc::new(crate::obs::recording::RecordingSink::default());
        let e = Engine::create_tuned(
            dir.path(),
            f.clone(),
            crate::tx::tests::CAP,
            OWNER,
            sink(),
            tuning,
        )
        .unwrap();
        let lab = e.token(TokenKind::Label, "L").unwrap();
        let a = e.token(TokenKind::EdgeType, "A").unwrap();
        let g = {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
            tx.abort();
            g
        };
        let hub = {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let hub = tx.create_node(&g, &[], &[]).unwrap();
            tx.commit().unwrap();
            hub
        };
        e.checkpoint().unwrap();
        let mut edges = Vec::new();
        for _ in 0..4 {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for _ in 0..T / 2 {
                let n = tx.create_node(&g, &[], &[]).unwrap();
                edges.push(tx.create_edge(&g, hub, n, a, &[]).unwrap());
            }
            tx.commit().unwrap();
        }
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for &id in &edges[..5] {
            tx.delete_edge(&g, id).unwrap();
        }
        tx.add_label(&g, hub, lab).unwrap();
        tx.commit().unwrap();
        let want = entries_of(&e, hub);
        assert_eq!(want[&(OUT, a)].0, 2 * T - 5);
        let stats = e.core().catalog.stats().exact();
        e.core().pool.write_dirty().unwrap();
        e.core().data.sync().unwrap();
        drop(e);
        f.crash(Crash::DropAll).unwrap();
        let e = Engine::open_tuned(dir.path(), f.clone(), crate::tx::tests::CAP, sink(), tuning)
            .unwrap();
        let rec = e.recovered();
        assert!(rec.groups >= 5, "redo ran over the commits: {rec:?}");
        assert_eq!(
            e.core().recounts.load(Ordering::Relaxed),
            0,
            "open recounted"
        );
        assert_eq!(entries_of(&e, hub), want, "the entries after redo");
        assert_eq!(e.core().catalog.stats().exact(), stats, "the statistics");
        intact(&e, "recovered");
        exact(&e, "recovered");
        e.close().unwrap();
    }
}

/// rmp #83 AC 6 (TS-12): the integrity check verifies degree entries: a
/// wrong count, a dense node without entries, and an entry of a node that
/// does not exist are each reported; a correct tree reports nothing.
#[test]
fn the_integrity_check_verifies_degree_entries() {
    let (_d, e) = db();
    let a = e.token(TokenKind::EdgeType, "A").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let hub = tx.create_node(&g, &[], &[]).unwrap();
    for _ in 0..T {
        let n = tx.create_node(&g, &[], &[]).unwrap();
        tx.create_edge(&g, hub, n, a, &[]).unwrap();
    }
    tx.commit().unwrap();
    intact(&e, "correct");
    let tree = e.store().tree(DEFAULT_DEGREE_TREE).unwrap().unwrap();
    let k = key(hub, OUT, a);
    let raw = |value: Option<&[u8]>, k: &[u8]| {
        e.commit(
            &[Write {
                tree,
                key: k,
                value,
                stamp: 0,
            }],
            Ids::default(),
        )
        .unwrap();
    };
    let problems = |want: &str| {
        let p = e.check_integrity().unwrap();
        assert!(p.iter().any(|m| m.contains(want)), "{want}: {p:?}");
    };
    raw(Some(&value(T - 1, 0)), &k);
    problems(&format!("its degree entry Some({})", T - 1));
    raw(None, &k);
    problems(&format!(
        "node {hub} has {T} adjacency entries and no degree entries"
    ));
    raw(Some(&value(T, 0)), &k);
    intact(&e, "repaired");
    let ghost = key(1 << 40, IN, a);
    raw(Some(&value(2, 0)), &ghost);
    problems("which is not a live node");
    problems("and no adjacency entry");
}

/// rmp #83 measurement for T (DECISION; not a gate): the leaves that a
/// node's adjacency prefix spans in an adjacency tree built by commits,
/// by degree, against the one leaf of a dense node's degree entries. Run
/// with `cargo nextest run -p lpg --run-ignored only lab_degree --no-capture`.
#[test]
#[ignore = "measurement"]
fn lab_degree_threshold_leaves_per_prefix() {
    use crate::storage::btree::node;
    use crate::storage::page::{self, PageType};
    use rand::rngs::ChaCha8Rng;
    use rand::{RngExt, SeedableRng};
    let (_d, e) = crate::tx::tests::db_with_cap(256 << 20);
    crate::tx::tests::pause_gc(&e);
    let a = e.token(TokenKind::EdgeType, "A").unwrap();
    let b = e.token(TokenKind::EdgeType, "B").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    tx.abort();
    // Hubs of degree 32 to 1 536 among 4 000 other nodes; edges arrive in a
    // random order over many commits, so the tree is built by splits.
    let degrees: Vec<u64> = (1..=48).map(|i| i * 32).collect();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let hubs: Vec<u64> = degrees
        .iter()
        .map(|_| tx.create_node(&g, &[], &[]).unwrap())
        .collect();
    let others: Vec<u64> = (0..4000)
        .map(|_| tx.create_node(&g, &[], &[]).unwrap())
        .collect();
    tx.commit().unwrap();
    let mut todo: Vec<(u64, u64)> = Vec::new();
    for (h, &d) in hubs.iter().zip(&degrees) {
        todo.extend((0..d).map(|i| (*h, others[(i as usize * 7 + *h as usize) % others.len()])));
    }
    let mut rng = ChaCha8Rng::seed_from_u64(83);
    for i in 0..others.len() * 4 {
        todo.push((
            others[i % others.len()],
            others[rng.random_range(0..others.len())],
        ));
    }
    for i in (1..todo.len()).rev() {
        todo.swap(i, rng.random_range(0..=i));
    }
    for chunk in todo.chunks(500) {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for (j, &(s, t)) in chunk.iter().enumerate() {
            tx.create_edge(&g, s, t, if j % 3 == 0 { b } else { a }, &[])
                .unwrap();
        }
        tx.commit().unwrap();
    }
    // Leaves per node, from the pages.
    let mut leaves_of: BTreeMap<u64, u64> = BTreeMap::new();
    let mut per_leaf = Vec::new();
    let mut stack = vec![g.adj.root()];
    while let Some(p) = stack.pop() {
        let pin = e.pool().fetch(p).unwrap();
        let pg = pin.read().unwrap();
        match page::page_type(&pg) {
            Some(PageType::Inner) => {
                stack.push(node::leftmost(&pg));
                node::inner_entries(&pg, |_, c| stack.push(c)).unwrap();
            }
            Some(PageType::Leaf) => {
                let mut nodes = std::collections::BTreeSet::new();
                let mut n = 0;
                node::leaf_entries(&pg, |_, en| {
                    nodes.insert(u64::from_be_bytes(en.key[..8].try_into().unwrap()));
                    n += 1;
                })
                .unwrap();
                per_leaf.push(n);
                for nd in nodes {
                    *leaves_of.entry(nd).or_insert(0) += 1;
                }
            }
            other => panic!("{other:?}"),
        }
    }
    per_leaf.sort_unstable();
    eprintln!(
        "adjacency leaves: {}, entries per leaf min {} median {} max {}",
        per_leaf.len(),
        per_leaf[0],
        per_leaf[per_leaf.len() / 2],
        per_leaf[per_leaf.len() - 1]
    );
    eprintln!("degree (OUT, as hub) -> leaves of its whole prefix");
    for (h, d) in hubs.iter().zip(&degrees) {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let total = tx.expand(&g, *h, OUT, None).unwrap().len()
            + tx.expand(&g, *h, IN, None).unwrap().len();
        tx.abort();
        eprintln!("{d:>5} (total {total:>5}) -> {}", leaves_of[h]);
    }
}

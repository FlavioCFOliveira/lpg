use crate::sync::Arc;
use crate::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::collections::BTreeMap;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;

use super::node::{self, BODY, MAX_INLINE, USABLE};
use super::*;
use crate::obs::recording::RecordingSink;
use crate::storage::engine::Engine;
use crate::storage::page::PAGE_SIZE;
use crate::test_support::{lpg_test, test_dirs};

pub(crate) fn engine(dir: &std::path::Path, cap: u64) -> Engine {
    Engine::create(
        dir,
        crate::test_support::no_flush(),
        cap,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
    )
    .unwrap()
}

/// The adjacency-shaped key `(node, direction, type, neighbour, edge)`,
/// big-endian, 29 bytes (TS-06).
pub(crate) fn adj_key(node: u64, dir: u8, ty: u32, nbr: u64, edge: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(29);
    k.extend_from_slice(&node.to_be_bytes());
    k.push(dir);
    k.extend_from_slice(&ty.to_be_bytes());
    k.extend_from_slice(&nbr.to_be_bytes());
    k.extend_from_slice(&edge.to_be_bytes());
    k
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn put(s: &Store<'_>, tree: Tree, k: &[u8], v: &[u8]) {
    s.apply(&[Write {
        tree,
        key: k,
        value: Some(v),
        stamp: 0,
    }])
    .unwrap();
}

fn scan(s: &Store<'_>, tree: Tree, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    s.scan_prefix(tree, prefix, |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        true
    })
    .unwrap();
    out
}

fn model_scan(m: &Model, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    m.range(prefix.to_vec()..)
        .take_while(|(k, _)| k.starts_with(prefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn assert_check_ok(s: &Store<'_>) -> crate::storage::check::Report {
    let mut r = s.check().unwrap();
    // These tests stamp entries themselves, with no commit of that time.
    r.problems.retain(|p| !p.contains("after the last commit"));
    assert!(
        r.is_ok(),
        "integrity check: {:#?}",
        &r.problems[..r.problems.len().min(20)]
    );
    r
}

fn tree_stats(r: &crate::storage::check::Report, id: u64) -> &crate::storage::check::TreeStats {
    r.trees.iter().find(|t| t.id == id).expect("tree in report")
}

fn value_for(rng: &mut ChaCha8Rng) -> Vec<u8> {
    let len = if rng.random_range(0..2000) == 0 {
        rng.random_range(MAX_INLINE + 1..4 * node::OVERFLOW_CAP)
    } else {
        rng.random_range(0..48)
    };
    let b: u8 = rng.random();
    (0..len).map(|i| b.wrapping_add(i as u8)).collect()
}

lpg_test! {
    /// AC: 10^6 random puts and deletes; `get` and prefix scans match a
    /// `BTreeMap` model, and the integrity check passes after every 10^4
    /// operations. Three phases (grow, shrink, grow) so that pages are freed
    /// and reused.
    fn a_million_random_puts_and_deletes_match_a_btreemap_model(ctx) {
        const OPS: usize = 1_000_000;
        const BATCH: usize = 100;
        let dir = &test_dirs()[0];
        let e = engine(dir.path(), 64 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let mut model = Model::new();
        let mut rng = ctx.stream("ops");
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut out = Vec::new();
        let (mut max_free, mut reused_after_peak) = (0u64, false);
        let mut cursor: Vec<u8> = Vec::new();
        let mut done = 0;
        while done < OPS {
            let put_share = match done {
                0..400_000 => 75,
                400_000..750_000 => 20,
                _ => 65,
            };
            let mut batch_keys: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::with_capacity(BATCH);
            for _ in 0..BATCH {
                if rng.random_range(0..100) < put_share || keys.is_empty() {
                    let k = adj_key(
                        rng.random_range(0..3000),
                        rng.random_range(0..2),
                        rng.random_range(0..4),
                        rng.random_range(0..3000),
                        rng.random_range(0..1 << 20),
                    );
                    batch_keys.push((k, Some(value_for(&mut rng))));
                } else {
                    // Existing keys: in the shrink phase mostly a contiguous run
                    // from a cursor, which empties whole leaves and subtrees;
                    // otherwise random ones, and sometimes absent ones.
                    let k = if put_share < 50 && rng.random_range(0..4) != 0 {
                        match model.range(cursor.clone()..).next() {
                            Some((k, _)) => {
                                cursor = k.clone();
                                cursor.push(0);
                                k.clone()
                            }
                            None => {
                                cursor.clear();
                                continue;
                            }
                        }
                    } else if rng.random_range(0..10) == 0 {
                        adj_key(rng.random_range(0..3000), 0, 0, 0, 0)
                    } else {
                        let i = rng.random_range(0..keys.len());
                        keys.swap_remove(i)
                    };
                    batch_keys.push((k, None));
                }
            }
            let batch: Vec<Write<'_>> = batch_keys
                .iter()
                .map(|(k, v)| Write {
                    tree,
                    key: k,
                    value: v.as_deref(),
                    stamp: 0,
                })
                .collect();
            s.apply(&batch).unwrap();
            for (k, v) in batch_keys {
                match v {
                    Some(v) => {
                        if model.insert(k.clone(), v).is_none() {
                            keys.push(k);
                        }
                    }
                    None => {
                        model.remove(&k);
                    }
                }
            }
            // `keys` may hold a deleted key twice; resync it with the model.
            done += BATCH;
            if done % 1_000 == 0 {
                cursor = adj_key(rng.random_range(0..3000), 0, 0, 0, 0);
            }
            if done % 10_000 == 0 {
                keys = model.keys().cloned().collect();
                let r = assert_check_ok(&s);
                assert_eq!(tree_stats(&r, tree.id()).entries, model.len() as u64);
                if r.free_pages + r.trunk_pages > max_free {
                    max_free = r.free_pages + r.trunk_pages;
                } else if done > 750_000 && r.free_pages + r.trunk_pages < max_free {
                    reused_after_peak = true;
                }
                for _ in 0..200 {
                    let k = adj_key(
                        rng.random_range(0..3000),
                        rng.random_range(0..2),
                        rng.random_range(0..4),
                        rng.random_range(0..3000),
                        0,
                    );
                    // A random probe (almost always absent) and a present key.
                    assert_eq!(s.get(tree, &k, &mut out).unwrap(), model.contains_key(&k));
                    if let Some(k) = keys.get(rng.random_range(0..keys.len().max(1))) {
                        assert!(s.get(tree, k, &mut out).unwrap());
                        assert_eq!(&out, &model[k]);
                    }
                }
                for _ in 0..20 {
                    let node = rng.random_range(0..3000u64);
                    let full = adj_key(node, rng.random_range(0..2), rng.random_range(0..4), 0, 0);
                    for prefix in [&full[..8], &full[..13]] {
                        assert_eq!(scan(&s, tree, prefix), model_scan(&model, prefix));
                    }
                }
            }
        }
        assert_eq!(scan(&s, tree, &[]), model_scan(&model, &[]));
        assert!(max_free > 0, "the shrink phase freed no page");
        assert!(reused_after_peak, "freed pages were not reused");
    }
}

lpg_test! {
    /// AC: a tree ten times larger than the memory cap reads back intact.
    fn a_tree_ten_times_larger_than_the_cap_reads_back_intact(ctx) {
        const CAP: u64 = 2 << 20;
        let dir = &test_dirs()[0];
        let e = engine(dir.path(), CAP);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let mut rng = ctx.stream("entries");
        let mut entries: Vec<(Vec<u8>, Vec<u8>)> = (0..260_000u64)
            .map(|i| {
                let k = adj_key(rng.random_range(0..50_000), 0, 1, rng.random(), i);
                let v = (0..rng.random_range(0..80))
                    .map(|j| (i as u8).wrapping_add(j))
                    .collect();
                (k, v)
            })
            .collect();
        // A batch copies each existing page it changes into memory reserved
        // from the cap (TS-16 step 6, TS-08 page copies), so a batch must touch
        // fewer pages than the cap holds: 100 random keys change at most about
        // 100 leaves and their parents, about 0.9 MiB of copies under a 2 MiB
        // cap. With 500 keys the copies alone need up to 4 MiB, and the batch
        // fails with `MemoryLimit`, as FR-LIM-007 requires.
        for chunk in entries.chunks(100) {
            let batch: Vec<Write<'_>> = chunk
                .iter()
                .map(|(k, v)| Write {
                    tree,
                    key: k,
                    value: Some(v),
                    stamp: 0,
                })
                .collect();
            s.apply(&batch).unwrap();
        }
        let r = assert_check_ok(&s);
        let bytes = r.page_count * PAGE_SIZE as u64;
        assert!(bytes >= 10 * CAP, "tree of {bytes} B is not 10x the cap");
        entries.shuffle(&mut rng);
        let mut out = Vec::new();
        for (k, v) in &entries {
            assert!(s.get(tree, k, &mut out).unwrap());
            assert_eq!(&out, v);
        }
        entries.sort();
        assert_eq!(scan(&s, tree, &[]), entries);
        assert!(e.accountant().peak() <= CAP);
    }
}

/// AC: overflow values round-trip, through replacement and deletion.
#[test]
fn overflow_values_round_trip() {
    for dir in test_dirs() {
        let e = engine(dir.path(), 16 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let sizes = [
            0,
            MAX_INLINE,
            MAX_INLINE + 1,
            node::OVERFLOW_CAP,
            node::OVERFLOW_CAP + 1,
            100_000,
            1 << 20,
        ];
        let value =
            |n: usize, salt: u8| -> Vec<u8> { (0..n).map(|i| (i % 251) as u8 ^ salt).collect() };
        let mut out = Vec::new();
        for (i, &n) in sizes.iter().enumerate() {
            put(&s, tree, &[i as u8], &value(n, 1));
        }
        for (i, &n) in sizes.iter().enumerate() {
            assert!(s.get(tree, &[i as u8], &mut out).unwrap());
            assert_eq!(out, value(n, 1), "size {n}");
        }
        let r = assert_check_ok(&s);
        let expected: u64 = sizes
            .iter()
            .filter(|&&n| n > MAX_INLINE)
            .map(|&n| n.div_ceil(node::OVERFLOW_CAP) as u64)
            .sum();
        assert_eq!(tree_stats(&r, tree.id()).overflow, expected);
        // Replace each value by the next size: inline <-> overflow.
        for (i, &n) in sizes.iter().enumerate() {
            let n2 = sizes[(i + 1) % sizes.len()];
            put(&s, tree, &[i as u8], &value(n2, 2));
            let _ = n;
        }
        for i in 0..sizes.len() {
            assert!(s.get(tree, &[i as u8], &mut out).unwrap());
            assert_eq!(out, value(sizes[(i + 1) % sizes.len()], 2));
        }
        let got = scan(&s, tree, &[]);
        assert_eq!(got.len(), sizes.len());
        let r = assert_check_ok(&s);
        assert!(r.free_pages > 0, "replaced chains were not freed");
        for i in 0..sizes.len() {
            s.apply(&[Write {
                tree,
                key: &[i as u8],
                value: None,
                stamp: 0,
            }])
            .unwrap();
        }
        let r = assert_check_ok(&s);
        assert_eq!(tree_stats(&r, tree.id()).overflow, 0);
        assert_eq!(tree_stats(&r, tree.id()).entries, 0);
    }
}

lpg_test! {
    /// AC: keys of 1 024 bytes work, splits included; a longer key is
    /// refused and the batch changes nothing.
    fn keys_at_the_limit_work_and_longer_keys_are_refused(ctx) {
        for dir in test_dirs() {
            let e = engine(dir.path(), 16 << 20);
            let s = e.store();
            let tree = s.create_tree().unwrap();
            // The same stream in each directory.
            let mut rng = ctx.stream("keys");
            let mut model = Model::new();
            for i in 0..300u32 {
                // Keys share no prefix beyond their first bytes, so delta
                // encoding saves nothing; values at the inline maximum.
                let mut k: Vec<u8> = (0..MAX_KEY).map(|_| rng.random()).collect();
                k[..4].copy_from_slice(&i.to_be_bytes());
                let v: Vec<u8> = (0..MAX_INLINE).map(|_| rng.random()).collect();
                put(&s, tree, &k, &v);
                model.insert(k, v);
            }
            let r = assert_check_ok(&s);
            assert!(tree_stats(&r, tree.id()).height >= 2);
            let mut out = Vec::new();
            for (k, v) in &model {
                assert!(s.get(tree, k, &mut out).unwrap());
                assert_eq!(&out, v);
            }
            let long = vec![7u8; MAX_KEY + 1];
            let before = (e.data().page_count(), s.check().unwrap().trees);
            let batch = [
                Write {
                    tree,
                    key: b"ok",
                    value: Some(b"v"),
                    stamp: 0,
                },
                Write {
                    tree,
                    key: &long,
                    value: Some(b"v"),
                    stamp: 0,
                },
            ];
            assert!(matches!(s.apply(&batch), Err(Error::InvalidArgument(_))));
            assert!(
                !s.get(tree, b"ok", &mut out).unwrap(),
                "batch was partly applied"
            );
            assert_eq!((e.data().page_count(), s.check().unwrap().trees), before);
            assert!(!s.get(tree, &long, &mut out).unwrap());
            e.check().unwrap();
        }
    }
}

/// Fill of each leaf: bytes used (high key, entries, restart array) over
/// the usable bytes, in key order, read through the right links.
fn leaf_fills(s: &Store<'_>, tree: Tree) -> Vec<f64> {
    // Left-most leaf: follow left-most children down.
    let mut p = tree.root();
    loop {
        let pin = s.pool.fetch(p).unwrap();
        let g = pin.read().unwrap();
        if node::level(&g) == 0 {
            break;
        }
        p = node::leftmost(&g);
    }
    let mut fills = Vec::new();
    while p != node::NONE {
        let pin = s.pool.fetch(p).unwrap();
        let g = pin.read().unwrap();
        let v = node::leaf_entries(&g, |_, _| {}).unwrap();
        let used = node::high_key(&g).map_or(0, <[u8]>::len) + v.used_bytes();
        fills.push(used as f64 / USABLE as f64);
        p = node::right(&g);
    }
    fills
}

lpg_test! {
    /// AC: when the right-most leaf splits, the left page is left 90 % full;
    /// other splits leave both pages at least half full.
    fn rightmost_split_fills_left_page_to_90_percent_and_others_to_half(ctx) {
        for dir in test_dirs() {
            let e = engine(dir.path(), 16 << 20);
            let s = e.store();
            // Appends: every split is a right-most split.
            let seq = s.create_tree().unwrap();
            let v = [5u8; 40];
            for i in 0..20_000u64 {
                put(&s, seq, &adj_key(i / 7, 0, 0, i, i), &v);
            }
            let fills = leaf_fills(&s, seq);
            assert!(fills.len() > 20);
            // One entry is at most 3 + 16 + 1 + 40 bytes here.
            let entry = 60.0 / USABLE as f64;
            for (i, f) in fills[..fills.len() - 1].iter().enumerate() {
                assert!(*f <= 0.90 && *f > 0.90 - entry, "leaf {i}: fill {f:.4}");
            }
            // Random order: splits are balanced.
            let rnd = s.create_tree().unwrap();
            let mut rng = ctx.stream("random-order");
            for i in 0..20_000u64 {
                put(
                    &s,
                    rnd,
                    &adj_key(rng.random_range(0..5000), 0, 0, rng.random(), i),
                    &v,
                );
            }
            let fills = leaf_fills(&s, rnd);
            let min = fills[..fills.len() - 1].iter().copied().fold(1.0, f64::min);
            assert!(min >= 0.5 - entry, "minimum leaf fill {min:.4}");
            let mean = fills.iter().sum::<f64>() / fills.len() as f64;
            assert!(mean > 0.6 && mean < 0.8, "mean leaf fill {mean:.4}");
            assert_check_ok(&s);
            let _ = BODY;
        }
    }
}

/// The value of a stable key: 100 bytes derived from it.
fn stable_value(k: &[u8]) -> Vec<u8> {
    k[k.len() - 4..].repeat(25)
}

lpg_test! {
    /// AC: readers running during splits (B-link) return every committed key
    /// exactly once. One writer inserts stable keys in random order, causing
    /// leaf, inner and root splits, while inserting and deleting volatile
    /// keys, which empties, frees and reuses pages. Readers check that every
    /// stable key committed before their operation started is found, and that
    /// scans return keys strictly ascending with each committed stable key
    /// exactly once.
    fn concurrent_readers_during_splits_see_every_committed_key_exactly_once(ctx) {
        const STABLE: usize = 60_000;
        const READERS: usize = 4;
        let dir = &test_dirs()[0];
        // A small cap, so pages are also evicted and re-read meanwhile.
        let e = engine(dir.path(), 4 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let mut rng = ctx.stream("stable");
        let mut stable: Vec<Vec<u8>> = (0..STABLE as u64)
            .map(|i| {
                let mut k = b"s".to_vec();
                k.extend_from_slice(&adj_key(rng.random_range(0..2000), 0, 0, rng.random(), i));
                k
            })
            .collect();
        stable.shuffle(&mut rng);
        let stable = &stable;
        let committed = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let reads = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for r in 0..READERS {
                let (committed, stop, reads) = (&committed, &stop, &reads);
                let mut rng = ctx.stream(&format!("reader-{r}"));
                sc.spawn(move || {
                    let mut out = Vec::new();
                    while !stop.load(Ordering::Acquire) {
                        let c = committed.load(Ordering::Acquire);
                        if c == 0 {
                            continue;
                        }
                        if r % 2 == 0 {
                            for _ in 0..100 {
                                let k = &stable[rng.random_range(0..c)];
                                assert!(s.get(tree, k, &mut out).unwrap(), "committed key missing");
                                assert_eq!(out, stable_value(k));
                            }
                        } else {
                            let mut seen: Vec<Vec<u8>> = Vec::with_capacity(c + 1000);
                            s.scan_prefix(tree, &[], |k, _| {
                                if let Some(last) = seen.last() {
                                    assert!(k > last.as_slice(), "scan not strictly ascending");
                                }
                                seen.push(k.to_vec());
                                true
                            })
                            .unwrap();
                            let mut want: Vec<&Vec<u8>> = stable[..c].iter().collect();
                            want.sort();
                            let got: Vec<&Vec<u8>> = seen.iter().filter(|k| k[0] == b's').collect();
                            // Every committed stable key once; later ones may
                            // also appear.
                            let mut j = 0;
                            for w in want {
                                while j < got.len() && got[j] < w {
                                    j += 1;
                                }
                                assert!(j < got.len() && got[j] == w, "committed key missed by scan");
                            }
                        }
                        reads.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            let mut wrng = ctx.stream("volatile");
            let mut volatile: Vec<Vec<u8>> = Vec::new();
            let mut max_listed = 0;
            for (i, chunk) in stable.chunks(50).enumerate() {
                let mut keys: Vec<(Vec<u8>, Option<Vec<u8>>)> = chunk
                    .iter()
                    .map(|k| (k.clone(), Some(stable_value(k))))
                    .collect();
                // Volatile keys: inserted in bursts, then deleted, so leaves
                // in their range empty and are freed while readers run.
                if i % 20 < 10 {
                    for _ in 0..60 {
                        let mut k = b"v".to_vec();
                        k.extend_from_slice(&wrng.random::<u64>().to_be_bytes());
                        volatile.push(k.clone());
                        keys.push((k, Some(vec![1u8; 100])));
                    }
                } else {
                    for _ in 0..60 {
                        if let Some(k) = volatile.pop() {
                            keys.push((k, None));
                        }
                    }
                }
                let batch: Vec<Write<'_>> = keys
                    .iter()
                    .map(|(k, v)| Write {
                        tree,
                        key: k,
                        value: v.as_deref(),
                        stamp: 0,
                    })
                    .collect();
                s.apply(&batch).unwrap();
                committed.store((i + 1) * 50, Ordering::Release);
                max_listed = max_listed.max(s.lock().free_list().pages().count());
            }
            // Reads overlapped the writes, and the writes freed pages.
            assert!(
                reads.load(Ordering::Relaxed) >= 10,
                "readers did not run during the writes"
            );
            assert!(max_listed > 0, "no page was freed while readers ran");
            while reads.load(Ordering::Relaxed) < 50 {
                std::thread::yield_now();
            }
            stop.store(true, Ordering::Release);
        });
        let r = assert_check_ok(&s);
        assert!(
            tree_stats(&r, tree.id()).height >= 3,
            "no inner split happened"
        );
    }
}

lpg_test! {
    /// rmp #501: a read through [`Nearby`] answers as one that descends,
    /// whatever batches ran since the leaf was kept: splits, emptied leaves
    /// that are unlinked, and freed pages taken again for other key ranges
    /// and for another tree. Keys move through two trees in windows. Of
    /// several [`Nearby`] a few read in each step, first where they read last,
    /// so that their leaves are many batches old: their pages hold another
    /// range of the same tree by then, and the keys are back in other
    /// pages. Each read is compared with the model, for keys that are
    /// present and absent.
    fn reads_through_kept_leaves_match_the_model_across_splits_and_page_reuse(ctx) {
        const READERS: usize = 24;
        let dir = &test_dirs()[0];
        let e = engine(dir.path(), 4 << 20);
        let s = e.store();
        let trees = [s.create_tree().unwrap(), s.create_tree().unwrap()];
        let mut models = [BTreeMap::new(), BTreeMap::<u64, Vec<u8>>::new()];
        let mut rng = ctx.stream("windows");
        let mut nears: Vec<(Nearby, u64)> = (0..READERS).map(|_| Default::default()).collect();
        let (mut out, mut max_listed) = (Vec::new(), 0);
        for round in 0..400u64 {
            // A window of keys filled in one tree and emptied in the other.
            let t = (round / 7 % 2) as usize;
            let at = rng.random_range(0..40u64) * 500;
            for (tree, fill) in [(t, true), (1 - t, false)] {
                let keys: Vec<[u8; 8]> = (at..at + 500)
                    .filter(|_| !fill || rng.random_range(0..4) > 0)
                    .map(u64::to_be_bytes)
                    .collect();
                let v = vec![round as u8; rng.random_range(1..120)];
                let batch: Vec<Write<'_>> = keys
                    .iter()
                    .map(|k| Write {
                        tree: trees[tree],
                        key: k,
                        value: fill.then_some(v.as_slice()),
                        stamp: 0,
                    })
                    .collect();
                s.apply(&batch).unwrap();
                for k in keys {
                    let k = u64::from_be_bytes(k);
                    if fill {
                        models[tree].insert(k, v.clone());
                    } else {
                        models[tree].remove(&k);
                    }
                }
                max_listed = max_listed.max(s.lock().free_list().pages().count());
                // Four of the readers each read on from their last key, where
                // only the first read meets an old leaf, and then a run of
                // ascending keys from the window or from anywhere.
                for i in 0..4 {
                    let (near, last) = &mut nears[rng.random_range(0..READERS)];
                    let from = if i == 0 {
                        at
                    } else {
                        rng.random_range(0..20_000)
                    };
                    let run = (from..from + 45).step_by(3);
                    for k in [*last, *last + 1].into_iter().chain(run) {
                        for (tree, model) in trees.iter().zip(&models) {
                            let key = k.to_be_bytes();
                            let hit = s
                                .get_stamped_near(*tree, &key, &mut out, Some(&mut *near))
                                .unwrap();
                            let got = hit.map(|_| out.clone());
                            assert_eq!(got.as_ref(), model.get(&k), "round {round} key {k}");
                        }
                    }
                    // The run ended at this key: its leaves are the ones kept.
                    *last = from + 42;
                }
            }
        }
        let used: u64 = nears.iter().map(|(n, _)| n.used).sum();
        assert!(used > 20_000, "only {used} reads found their leaf kept");
        assert!(max_listed > 20, "only {max_listed} pages were free at once");
        assert_check_ok(&s);
    }
}

lpg_test! {
    /// rmp #501: readers that walk the stable keys in ascending order
    /// through [`Nearby`], while a writer fills and empties the ranges
    /// between them, find every stable key. A leaf that holds one splits
    /// but is never freed, so the writer also takes blocks of stable keys
    /// out and puts them back after other batches, which frees kept leaves
    /// and takes their pages again. A block's counter is odd while its keys
    /// are out: a key must be found when the counter was even and the same
    /// before and after the read. Each reader walks again where it walked
    /// some batches ago.
    fn concurrent_reads_through_kept_leaves_miss_no_key(ctx) {
        const STABLE: u64 = 4_000;
        // About four leaves of stable keys.
        const BLOCK: u64 = 400;
        let dir = &test_dirs()[0];
        let e = engine(dir.path(), 4 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let stable = |i: u64| (i * 1_000).to_be_bytes();
        let value = |k: [u8; 8]| k.repeat(8);
        for i in 0..STABLE {
            put(&s, tree, &stable(i), &value(stable(i)));
        }
        let stop = AtomicBool::new(false);
        let used = AtomicUsize::new(0);
        let blocks: Vec<AtomicUsize> = (0..STABLE / BLOCK).map(|_| AtomicUsize::new(0)).collect();
        std::thread::scope(|sc| {
            for r in 0..3 {
                let (stop, used, blocks) = (&stop, &used, &blocks);
                let mut rng = ctx.stream(&format!("reader-{r}"));
                sc.spawn(move || {
                    let mut nears: Vec<(Nearby, u64)> =
                        (0..8).map(|_| Default::default()).collect();
                    let mut out = Vec::new();
                    while !stop.load(Ordering::Acquire) {
                        let (near, last) = &mut nears[rng.random_range(0..8)];
                        let from = rng.random_range(0..STABLE - 200);
                        let again = std::mem::replace(last, from + 199);
                        for i in (again..STABLE.min(again + 20)).chain(from..from + 200) {
                            let block = &blocks[(i / BLOCK) as usize];
                            let before = block.load(Ordering::SeqCst);
                            let k = stable(i);
                            let hit = s
                                .get_stamped_near(tree, &k, &mut out, Some(&mut *near))
                                .unwrap();
                            if before % 2 == 0 && block.load(Ordering::SeqCst) == before {
                                assert!(hit.is_some(), "stable key {i} missing");
                            }
                            if hit.is_some() {
                                assert_eq!(out, value(k));
                            }
                        }
                    }
                    let n: u64 = nears.iter().map(|(n, _)| n.used).sum();
                    used.fetch_add(n as usize, Ordering::Relaxed);
                });
            }
            let mut rng = ctx.stream("writer");
            let mut full: Vec<u64> = Vec::new();
            let mut out_block: Option<u64> = None;
            for round in 0..1_500 {
                if round % 5 == 0 {
                    // Puts back the block that is out, or takes one out.
                    let (b, back) = match out_block.take() {
                        Some(b) => (b, true),
                        None => (rng.random_range(0..STABLE / BLOCK), false),
                    };
                    let keys: Vec<([u8; 8], Vec<u8>)> = (b * BLOCK..(b + 1) * BLOCK)
                        .map(|i| (stable(i), value(stable(i))))
                        .collect();
                    let batch: Vec<Write<'_>> = keys
                        .iter()
                        .map(|(k, v)| Write {
                            tree,
                            key: k,
                            value: back.then_some(v.as_slice()),
                            stamp: 0,
                        })
                        .collect();
                    if back {
                        s.apply(&batch).unwrap();
                        blocks[b as usize].fetch_add(1, Ordering::SeqCst);
                    } else {
                        blocks[b as usize].fetch_add(1, Ordering::SeqCst);
                        s.apply(&batch).unwrap();
                        out_block = Some(b);
                    }
                }
                let fill = full.len() < 8 || (full.len() < 40 && round % 2 == 0);
                let at = if fill {
                    rng.random_range(0..STABLE)
                } else {
                    full.swap_remove(rng.random_range(0..full.len()))
                };
                if fill {
                    full.push(at);
                }
                let keys: Vec<[u8; 8]> = (1..400).map(|j| (at * 1_000 + j).to_be_bytes()).collect();
                let batch: Vec<Write<'_>> = keys
                    .iter()
                    .map(|k| Write {
                        tree,
                        key: k,
                        value: fill.then_some(&[7u8; 60][..]),
                        stamp: 0,
                    })
                    .collect();
                s.apply(&batch).unwrap();
            }
            stop.store(true, Ordering::Release);
        });
        assert!(used.load(Ordering::Relaxed) > 1_000, "no leaf was kept");
        assert_check_ok(&s);
    }
}

/// A tree of `n` keys `10 i`, each with itself as its value, and a
/// [`Nearby`] that keeps the leaf of key `10 at`.
fn kept_leaf(s: &Store<'_>, n: u64, at: u64) -> (Tree, Nearby, u64) {
    let tree = s.create_tree().unwrap();
    for i in 0..n {
        let k = (10 * i).to_be_bytes();
        put(s, tree, &k, &k);
    }
    let mut near = Nearby::default();
    let key = (10 * at).to_be_bytes();
    for _ in 0..3 {
        assert_eq!(near_get(s, tree, &mut near, 10 * at), Some(key.to_vec()));
    }
    let page = near.find(tree.id, &key, s.applied()).expect("a kept leaf");
    assert_ne!(page, tree.root);
    (tree, near, page)
}

/// The value of key `k` in `tree`, read through `near`.
fn near_get(s: &Store<'_>, tree: Tree, near: &mut Nearby, k: u64) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    s.get_stamped_near(tree, &k.to_be_bytes(), &mut out, Some(near))
        .unwrap()
        .map(|_| out)
}

/// rmp #501: each check a read makes of the leaf it kept, under the latch,
/// alone. The batch that changes the leaf counts as one still running
/// ([`Nearby::assume_applied`]), which the number of the last applied batch
/// does not show: a leaf that split, one that was emptied and unlinked, a
/// page of another tree and one that is no leaf.
#[test]
fn a_kept_leaf_is_left_once_it_split_or_was_freed_or_is_another_page() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let write = |tree: Tree, keys: std::ops::Range<u64>, put: bool| {
        let keys: Vec<[u8; 8]> = keys.map(u64::to_be_bytes).collect();
        let batch: Vec<Write<'_>> = keys
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: put.then_some(&k[..]),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    };
    let high = |page: u64| {
        let pin = e.pool().fetch(page).unwrap();
        let g = pin.read().unwrap();
        u64::from_be_bytes(padded(node::high_key(&g).unwrap()))
    };
    // A split: the leaf keeps the lower keys, and those moved are found.
    let (tree, mut near, page) = kept_leaf(&s, 3_000, 1_500);
    let was = high(page);
    write(tree, 15_001..15_009, true);
    write(tree, was - 2_000..was, true);
    assert!(high(page) < was, "the leaf did not split");
    near.assume_applied(s.applied());
    for k in [was - 1, high(page), 15_000] {
        assert_eq!(
            near_get(&s, tree, &mut near, k),
            Some(k.to_be_bytes().to_vec()),
            "{k}"
        );
    }
    // Every key of the leaf deleted: its range joins the leaf to its right,
    // where a new key of the range is.
    let (tree, mut near, page) = kept_leaf(&s, 3_000, 1_500);
    write(tree, 0..high(page), false);
    assert!(node::is_deleted(
        &e.pool().fetch(page).unwrap().read().unwrap()
    ));
    write(tree, 15_000..15_001, true);
    near.assume_applied(s.applied());
    assert_eq!(
        near_get(&s, tree, &mut near, 15_000),
        Some(15_000u64.to_be_bytes().to_vec())
    );
    // The page holds a leaf of another tree, which has other keys.
    let (tree, mut near, _) = kept_leaf(&s, 3_000, 1_500);
    let other = s.create_tree().unwrap();
    put(&s, other, &1u64.to_be_bytes(), b"other");
    near.assume_applied(s.applied());
    near.replace_page(tree.id, other.root);
    assert_eq!(
        near_get(&s, tree, &mut near, 15_000),
        Some(15_000u64.to_be_bytes().to_vec())
    );
    // The page is an inner page of the same tree.
    let (tree, mut near, _) = kept_leaf(&s, 3_000, 1_500);
    near.replace_page(tree.id, tree.root);
    assert_eq!(
        near_get(&s, tree, &mut near, 15_000),
        Some(15_000u64.to_be_bytes().to_vec())
    );
    // No read reported a damaged page.
    assert_check_ok(&s);
}

/// rmp #501: a kept leaf is used only while no batch was applied since. Its
/// page is freed and then holds a leaf of the same tree for higher keys, which
/// passes every check under the latch; the key read is in another page.
#[test]
fn a_kept_leaf_whose_page_was_taken_again_is_not_read() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let (tree, mut near, page) = kept_leaf(&s, 3_000, 1_500);
    let write = |keys: std::ops::Range<u64>, put: bool| {
        let keys: Vec<[u8; 8]> = keys.map(u64::to_be_bytes).collect();
        let batch: Vec<Write<'_>> = keys
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: put.then_some(&k[..]),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    };
    write(0..20_000, false);
    write(15_000..15_001, true);
    write(100_000..140_000, true);
    {
        let pin = e.pool().fetch(page).unwrap();
        let g = pin.read().unwrap();
        assert_eq!(page::tree(&g), tree.id);
        assert_eq!(page::page_type(&g), Some(PageType::Leaf));
        assert!(!node::is_deleted(&g) && !node::beyond_high_key(&g, &15_000u64.to_be_bytes()));
        let mut found = Vec::new();
        node::leaf_for_each_from(&g, &[], &mut Vec::new(), |k, _, _| {
            found.push(k.to_vec());
            true
        })
        .unwrap();
        assert!(
            found[0] >= 100_000u64.to_be_bytes().to_vec(),
            "not taken again"
        );
    }
    assert_eq!(
        near_get(&s, tree, &mut near, 15_000),
        Some(15_000u64.to_be_bytes().to_vec())
    );
}

/// rmp #501: a descent that ends in another leaf and does not keep it
/// forgets the bounds of the one kept before: they are not the bounds of the
/// leaf the read ended in.
#[test]
fn a_descent_to_another_leaf_forgets_the_bounds_of_the_last_one() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let (tree, mut near, _) = kept_leaf(&s, 3_000, 500);
    // The first of two far reads still keeps its leaf, the second does not.
    for (k, kept) in [(15_000, true), (25_000, false)] {
        assert_eq!(
            near_get(&s, tree, &mut near, k),
            Some(k.to_be_bytes().to_vec())
        );
        let found = near.find(tree.id, &k.to_be_bytes(), s.applied());
        assert_eq!(found.is_some(), kept, "{k}");
    }
    for k in [15_000u64, 5_000, 25_000] {
        assert_eq!(
            near_get(&s, tree, &mut near, k),
            Some(k.to_be_bytes().to_vec())
        );
    }
}

/// The first 8 bytes of `k`, zeros after its end: a separator is cut short.
fn padded(k: &[u8]) -> [u8; 8] {
    let mut b = [0; 8];
    b[..k.len()].copy_from_slice(k);
    b
}

/// rmp #501: what a kept leaf saves, and what it costs where it saves
/// nothing, in page requests of a tree of three levels. Ascending keys take
/// one request each and one descent per leaf; two reads in each of
/// many leaves take one descent and one request; reads of keys far apart
/// take their descent alone, and no leaf's bounds are ever copied for them,
/// nor for a tree whose root is its only leaf.
#[test]
fn neighbouring_reads_make_one_descent_per_leaf_and_far_reads_keep_nothing() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 64 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let keys: Vec<Vec<u8>> = (0..12_000u64)
        .map(|i| [&(i / 2).to_be_bytes()[..], &(i % 2).to_be_bytes(), &[7; 16]].concat())
        .collect();
    let value = [5u8; 300];
    for part in keys.chunks(500) {
        let batch: Vec<Write<'_>> = part
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: Some(&value),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    }
    let stats = assert_check_ok(&s);
    let (height, leaves) = {
        let t = tree_stats(&stats, tree.id());
        (t.height, t.leaves)
    };
    assert_eq!(height, 3);
    let requests = |near: &mut Nearby, which: &[usize]| {
        let before = e.pool().fetches();
        let mut out = Vec::new();
        for &i in which {
            let hit = s.get_stamped_near(tree, &keys[i], &mut out, Some(&mut *near));
            assert!(hit.unwrap().is_some());
        }
        e.pool().fetches() - before
    };
    let n = keys.len() as u64;
    let all: Vec<usize> = (0..keys.len()).collect();
    let mut near = Nearby::default();
    let got = requests(&mut near, &all);
    // A read that leaves a kept leaf knows it from the bounds: it descends
    // without a request for that leaf.
    assert!(
        got <= n + 2 * leaves + 2 * 2,
        "{got} requests, {leaves} leaves"
    );
    assert!(near.used >= n - leaves - 2, "{} of {n}", near.used);

    // Pairs of neighbours, 101 pairs apart: never two pairs in one leaf.
    let pairs: Vec<usize> = (0..2_000)
        .flat_map(|i| {
            let first = 2 * (i * 101 % 6_000);
            [first, first + 1]
        })
        .collect();
    let mut near = Nearby::default();
    let got = requests(&mut near, &pairs);
    // A pair that two leaves share takes two descents.
    assert!(
        (8_000..8_800).contains(&got),
        "{got} requests for 2 000 pairs"
    );

    let far: Vec<usize> = (0..4_000).map(|i| i * 1_009 % keys.len()).collect();
    let mut near = Nearby::default();
    assert_eq!(requests(&mut near, &far), 3 * 4_000);
    assert!(!near.keeps(), "the bounds of a leaf were kept");

    // A tree of one leaf: the descent is one request already.
    let small = s.create_tree().unwrap();
    put(&s, small, &1u64.to_be_bytes(), b"v");
    for _ in 0..5 {
        assert_eq!(near_get(&s, small, &mut near, 1), Some(b"v".to_vec()));
    }
    assert!(!near.keeps(), "the leaf of a tree of one leaf was kept");
}

/// Finds the leaves of a batch of `ids` in `tree` for keys at or above
/// `suffix`, in the first set of `near`.
fn find_ahead(s: &Store<'_>, tree: Tree, near: &mut Nearby, suffix: &[u8], ids: &[u64]) -> bool {
    let places = &mut near.ahead_mut()[0];
    places.start(suffix, ids.iter().copied().map(Some));
    s.find_ahead(tree, places)
}

lpg_test! {
    /// rmp #681: a read at a leaf found ahead answers as one that descends,
    /// whatever batches ran since: splits, emptied leaves that are unlinked,
    /// and freed pages taken again for other keys and for another tree. Keys of
    /// an identifier and a direction move through two trees in windows. A
    /// batch of rows is read long after its leaves were found, or at once, in
    /// the order of its rows, in every direction, below and above the one its
    /// leaves were found for, and with pages touched together or not.
    fn reads_at_leaves_found_ahead_match_the_model_across_splits_and_page_reuse(ctx) {
        const IDS: u64 = 8_000;
        // Pages are touched together only in the larger pool.
        for cap in [4 << 20, 512 << 20] {
            let dir = &test_dirs()[0];
            let sub = dir.path().join(cap.to_string());
            std::fs::create_dir(&sub).unwrap();
            let e = engine(&sub, cap);
            let s = e.store();
            let trees = [s.create_tree().unwrap(), s.create_tree().unwrap()];
            let mut models = [Model::new(), Model::new()];
            let mut rng = ctx.stream("windows");
            let mut batches: Vec<(Nearby, usize, Vec<u64>)> =
                (0..12).map(|_| Default::default()).collect();
            let (mut out, mut max_listed) = (Vec::new(), 0);
            let key = |id: u64, dir: u8| [&id.to_be_bytes()[..], &[dir]].concat();
            for round in 0..300u64 {
                let t = (round / 7 % 2) as usize;
                let at = rng.random_range(0..IDS / 200) * 200;
                for (tree, fill) in [(t, true), (1 - t, false)] {
                    let keys: Vec<Vec<u8>> = (at..at + 200)
                        .flat_map(|id| [key(id, 0), key(id, 1), key(id, 2)])
                        .filter(|_| !fill || rng.random_range(0..4) > 0)
                        .collect();
                    let v = vec![round as u8; rng.random_range(1..120)];
                    let batch: Vec<Write<'_>> = keys
                        .iter()
                        .map(|k| Write {
                            tree: trees[tree],
                            key: k,
                            value: fill.then_some(v.as_slice()),
                            stamp: 0,
                        })
                        .collect();
                    s.apply(&batch).unwrap();
                    for k in keys {
                        if fill {
                            models[tree].insert(k, v.clone());
                        } else {
                            models[tree].remove(&k);
                        }
                    }
                    max_listed = max_listed.max(s.lock().free_list().pages().count());
                    let (near, tree, ids) = &mut batches[rng.random_range(0..12)];
                    for again in [false, true] {
                        if again {
                            *tree = rng.random_range(0..2);
                            *ids = (0..rng.random_range(1..60))
                                .map(|_| if rng.random_bool(0.3) {
                                    at + rng.random_range(0..200)
                                } else {
                                    rng.random_range(0..IDS)
                                })
                                .collect();
                            find_ahead(&s, trees[*tree], near, &[rng.random_range(0..3)], ids);
                        }
                        for (i, id) in ids.iter().enumerate() {
                            let places = &mut near.ahead_mut()[0];
                            places.go_to(i);
                            if i % 16 == 0 {
                                s.touch_ahead(places);
                            }
                            // Now and then a key of another row or tree.
                            let id = if rng.random_range(0..20) == 0 { rng.random_range(0..IDS) } else { *id };
                            let tree = if rng.random_range(0..20) == 0 { 1 - *tree } else { *tree };
                            for d in 0..3 {
                                let k = key(id, d);
                                let hit = s
                                    .get_stamped_near(trees[tree], &k, &mut out, Some(&mut *near))
                                    .unwrap();
                                let got = hit.map(|_| out.clone());
                                assert_eq!(
                                    got.as_ref(),
                                    models[tree].get(&k),
                                    "round {round}, again {again}, row {i}, key {k:?}"
                                );
                            }
                        }
                    }
                }
            }
            let used: u64 = batches.iter().map(|(n, ..)| n.used_ahead).sum();
            assert!(used > 10_000, "only {used} reads used a leaf found ahead");
            assert!(max_listed > 20, "only {max_listed} pages were free at once");
            assert_check_ok(&s);
        }
    }
}

lpg_test! {
    /// rmp #681: readers that find the leaves of batches of keys, in any
    /// order, and touch them together, find every key that stayed, while a
    /// writer takes blocks of keys out, which frees their leaves, and puts
    /// others back, which takes the pages again. A block's counter is odd while
    /// its keys are out, as in
    /// [`concurrent_reads_through_kept_leaves_miss_no_key`].
    fn concurrent_reads_at_leaves_found_ahead_miss_no_key(ctx) {
        const KEYS: u64 = 8_000;
        // About four leaves.
        const BLOCK: u64 = 400;
        let dir = &test_dirs()[0];
        let e = engine(dir.path(), 512 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let value = |k: u64| k.to_be_bytes().repeat(8);
        let write = |block: u64, put: bool| {
            let keys: Vec<([u8; 8], Vec<u8>)> = (block * BLOCK..(block + 1) * BLOCK)
                .map(|k| (k.to_be_bytes(), value(k)))
                .collect();
            let batch: Vec<Write<'_>> = keys
                .iter()
                .map(|(k, v)| Write {
                    tree,
                    key: k,
                    value: put.then_some(v.as_slice()),
                    stamp: 0,
                })
                .collect();
            s.apply(&batch).unwrap();
        };
        (0..KEYS / BLOCK).for_each(|b| write(b, true));
        let stop = AtomicBool::new(false);
        let used = AtomicUsize::new(0);
        let blocks: Vec<AtomicUsize> = (0..KEYS / BLOCK).map(|_| AtomicUsize::new(0)).collect();
        std::thread::scope(|sc| {
            for r in 0..3 {
                let (stop, used, blocks) = (&stop, &used, &blocks);
                let mut rng = ctx.stream(&format!("reader-{r}"));
                sc.spawn(move || {
                    let mut near = Nearby::default();
                    let mut out = Vec::new();
                    while !stop.load(Ordering::Acquire) {
                        let ids: Vec<u64> =
                            (0..rng.random_range(1..60)).map(|_| rng.random_range(0..KEYS)).collect();
                        find_ahead(&s, tree, &mut near, &[], &ids);
                        for (i, id) in ids.iter().enumerate() {
                            let places = &mut near.ahead_mut()[0];
                            places.go_to(i);
                            if i % 16 == 0 {
                                s.touch_ahead(places);
                            }
                            let block = &blocks[(id / BLOCK) as usize];
                            let before = block.load(Ordering::SeqCst);
                            let hit = s
                                .get_stamped_near(tree, &id.to_be_bytes(), &mut out, Some(&mut near))
                                .unwrap();
                            if before % 2 == 0 && block.load(Ordering::SeqCst) == before {
                                assert!(hit.is_some(), "key {id} missing");
                            }
                            if hit.is_some() {
                                assert_eq!(out, value(*id));
                            }
                        }
                    }
                    used.fetch_add(near.used_ahead as usize, Ordering::Relaxed);
                });
            }
            let mut rng = ctx.stream("writer");
            let mut away: Vec<u64> = Vec::new();
            for _ in 0..3_000 {
                // Up to six blocks are out at a time.
                if away.len() == 6 || (!away.is_empty() && rng.random_bool(0.5)) {
                    let b = away.swap_remove(rng.random_range(0..away.len()));
                    write(b, true);
                    blocks[b as usize].fetch_add(1, Ordering::SeqCst);
                } else {
                    let b = rng.random_range(0..KEYS / BLOCK);
                    if !away.contains(&b) {
                        blocks[b as usize].fetch_add(1, Ordering::SeqCst);
                        write(b, false);
                        away.push(b);
                    }
                }
            }
            stop.store(true, Ordering::Release);
        });
        let used = used.load(Ordering::Relaxed);
        assert!(used > 1_000, "only {used} reads used a leaf found ahead");
        assert_check_ok(&s);
    }
}

/// A tree of the keys `10 i` below `10 n`, each its own value, and a
/// [`Nearby`] with the leaf of key `10 at` found ahead, which is returned.
fn found_leaf(s: &Store<'_>, n: u64, at: u64) -> (Tree, Nearby, u64) {
    let tree = s.create_tree().unwrap();
    for i in 0..n {
        let k = (10 * i).to_be_bytes();
        put(s, tree, &k, &k);
    }
    let mut near = Nearby::default();
    assert!(find_ahead(s, tree, &mut near, &[], &[10 * at]));
    let page = near.ahead_mut()[0].leaf(None);
    assert_ne!(page, 0);
    (tree, near, page)
}

/// rmp #681: each check a read makes of the leaf found ahead, alone, as
/// [`a_kept_leaf_is_left_once_it_split_or_was_freed_or_is_another_page`] for
/// a kept one: the batch that changed the leaf counts as still running.
#[test]
fn a_leaf_found_ahead_is_left_once_it_split_or_was_freed_or_is_another_page() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let write = |tree: Tree, keys: std::ops::Range<u64>, put: bool| {
        let keys: Vec<[u8; 8]> = keys.map(u64::to_be_bytes).collect();
        let batch: Vec<Write<'_>> = keys
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: put.then_some(&k[..]),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    };
    let high = |page: u64| {
        let pin = e.pool().fetch(page).unwrap();
        let g = pin.read().unwrap();
        u64::from_be_bytes(padded(node::high_key(&g).unwrap()))
    };
    let value = Some(15_000u64.to_be_bytes().to_vec());
    // Used while nothing changed.
    let (tree, mut near, page) = found_leaf(&s, 3_000, 1_500);
    assert_eq!(near_get(&s, tree, &mut near, 15_000), value);
    assert_eq!(near.used_ahead, 1);
    // A split that moves the key to the page to the right.
    write(tree, 14_000..15_000, true);
    assert!(high(page) <= 15_000, "the key did not move");
    near.ahead_mut()[0].assume_applied(s.applied());
    assert_eq!(near_get(&s, tree, &mut near, 15_000), value);
    // The leaf is emptied: its range joins the leaf to its right.
    let (tree, mut near, page) = found_leaf(&s, 3_000, 1_500);
    write(tree, 0..high(page), false);
    assert!(node::is_deleted(
        &e.pool().fetch(page).unwrap().read().unwrap()
    ));
    write(tree, 15_000..15_001, true);
    near.ahead_mut()[0].assume_applied(s.applied());
    assert_eq!(near_get(&s, tree, &mut near, 15_000), value);
    // The page holds a leaf of another tree.
    let (tree, mut near, _) = found_leaf(&s, 3_000, 1_500);
    let other = s.create_tree().unwrap();
    put(&s, other, &1u64.to_be_bytes(), b"other");
    near.ahead_mut()[0].assume_applied(s.applied());
    near.ahead_mut()[0].leaf(Some(other.root));
    assert_eq!(near_get(&s, tree, &mut near, 15_000), value);
    // The page is an inner page of the same tree.
    let (tree, mut near, _) = found_leaf(&s, 3_000, 1_500);
    near.ahead_mut()[0].leaf(Some(tree.root));
    assert_eq!(near_get(&s, tree, &mut near, 15_000), value);
    assert_eq!(near.used_ahead, 0);
    assert_check_ok(&s);
}

/// rmp #681: a leaf found ahead is used only while no batch was applied
/// since ([`a_kept_leaf_whose_page_was_taken_again_is_not_read`]).
#[test]
fn a_leaf_found_ahead_whose_page_was_taken_again_is_not_read() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let (tree, mut near, page) = found_leaf(&s, 3_000, 1_500);
    let write = |keys: std::ops::Range<u64>, put: bool| {
        let keys: Vec<[u8; 8]> = keys.map(u64::to_be_bytes).collect();
        let batch: Vec<Write<'_>> = keys
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: put.then_some(&k[..]),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    };
    write(0..20_000, false);
    write(15_000..15_001, true);
    write(100_000..140_000, true);
    {
        let pin = e.pool().fetch(page).unwrap();
        let g = pin.read().unwrap();
        assert_eq!(page::tree(&g), tree.id);
        assert_eq!(page::page_type(&g), Some(PageType::Leaf));
        assert!(!node::is_deleted(&g) && !node::beyond_high_key(&g, &15_000u64.to_be_bytes()));
        let mut found = Vec::new();
        node::leaf_for_each_from(&g, &[], &mut Vec::new(), |k, _, _| {
            found.push(k.to_vec());
            true
        })
        .unwrap();
        assert!(
            found[0] >= 100_000u64.to_be_bytes().to_vec(),
            "not taken again"
        );
    }
    assert_eq!(
        near_get(&s, tree, &mut near, 15_000),
        Some(15_000u64.to_be_bytes().to_vec())
    );
}

/// rmp #681: the page requests of far reads whose leaves were found ahead,
/// in a tree of three levels, and the keys a found leaf serves. A batch
/// requests each inner page it needs a few times and each read one leaf; the
/// pages touched count nothing. The leaves of the keys `(id, 1)` also serve
/// `(id, 2)` or are left, and never serve `(id, 0)`, which the leaf before may
/// hold. In a database opened again nothing is in the cache: nothing is
/// found, and nothing is read.
#[test]
fn far_reads_of_a_batch_share_the_inner_pages_and_read_nothing_ahead() {
    const IDS: u64 = 6_000;
    // This thread's requests: the engine's own threads read pages too.
    let requests = || {
        let c = crate::storage::counters::current();
        c.hits + c.misses
    };
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 512 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let key = |id: u64, dir: u64| {
        let mut k = [&id.to_be_bytes()[..], &dir.to_be_bytes()].concat();
        k.extend([7; 16]);
        k
    };
    let keys: Vec<Vec<u8>> = (0..IDS)
        .flat_map(|id| (0..3).map(move |dir| key(id, dir)))
        .collect();
    let value = [5u8; 300];
    for part in keys.chunks(500) {
        let batch: Vec<Write<'_>> = part
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: Some(&value),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    }
    let stats = assert_check_ok(&s);
    let (height, inners) = {
        let t = tree_stats(&stats, tree.id());
        (t.height, t.inner)
    };
    assert_eq!(height, 3);
    let suffix = 1u64.to_be_bytes();
    let read = |near: &mut Nearby, ids: &[u64], dirs: &[u64]| {
        let mut out = Vec::new();
        for (i, &id) in ids.iter().enumerate() {
            let places = &mut near.ahead_mut()[0];
            places.go_to(i);
            if i % 16 == 0 {
                s.touch_ahead(places);
            }
            for &d in dirs {
                let hit = s.get_stamped_near(tree, &key(id, d), &mut out, Some(&mut *near));
                assert!(hit.unwrap().is_some(), "({id}, {d})");
            }
        }
    };
    let far: Vec<u64> = (0..IDS).map(|i| i * 1_009 % IDS).collect();
    let mut near = Nearby::default();
    let before = requests();
    for batch in far.chunks(1_000) {
        assert!(find_ahead(&s, tree, &mut near, &suffix, batch));
        read(&mut near, batch, &[1]);
    }
    let got = requests() - before;
    assert_eq!(near.used_ahead, IDS);
    // Six batches, each with a descent to each of the lowest inner pages.
    assert!(
        got <= IDS + 6 * 2 * inners,
        "{got} requests, {inners} inner pages"
    );
    assert_eq!(near.far(), IDS, "each read is in another leaf");

    // Every direction of every node.
    for batch in far.chunks(1_000) {
        assert!(find_ahead(&s, tree, &mut near, &suffix, batch));
        read(&mut near, batch, &[0, 1, 2]);
    }

    // More rows than a batch has places: the others descend.
    let mut near = Nearby::default();
    assert!(find_ahead(&s, tree, &mut near, &suffix, &far[..1_500]));
    read(&mut near, &far[..1_500], &[1]);
    assert_eq!(near.used_ahead, ahead::ROWS as u64);

    // A tree of one leaf has no inner page.
    let small = s.create_tree().unwrap();
    put(&s, small, &1u64.to_be_bytes(), b"v");
    assert!(!find_ahead(&s, small, &mut near, &[], &[1]));

    // A key of another tree, and a row without a leaf, cost their descent.
    let cost = |near: &mut Nearby, tree: Tree, id: u64| {
        let before = requests();
        s.get_stamped_near(tree, &key(id, 1), &mut Vec::new(), Some(near))
            .unwrap();
        requests() - before
    };
    let mut near = Nearby::default();
    let places = &mut near.ahead_mut()[0];
    places.start(&suffix, [Some(3_000), None].into_iter());
    assert!(s.find_ahead(tree, places));
    assert_eq!(cost(&mut near, small, 3_000), 1);
    near.ahead_mut()[0].go_to(1);
    assert_eq!(cost(&mut near, tree, 0), 3);
    near.ahead_mut()[0].go_to(0);
    assert_eq!(cost(&mut near, tree, 3_000), 1);

    // A search that comes to an inner page left of its key, as it does while
    // a split has not reached the parent, goes on to the right.
    let left = {
        let pin = e.pool().fetch(tree.root).unwrap();
        let g = pin.read().unwrap();
        node::inner_child(&g, &[]).unwrap().1
    };
    let mut near = Nearby::default();
    let places = &mut near.ahead_mut()[0];
    places.start(&suffix, [Some(IDS - 1)].into_iter());
    assert!(s.find_ahead(Tree { root: left, ..tree }, places));
    assert_eq!(cost(&mut near, tree, IDS - 1), 1);

    // The leaves are those of the batch applied before the search, whatever
    // was applied during it.
    ahead::SEARCHED.set(Some(|s| {
        s.create_tree().unwrap();
    }));
    let applied = s.applied();
    assert!(find_ahead(&s, tree, &mut near, &suffix, &[3_000]));
    assert!(s.applied() > applied);
    read(&mut near, &[3_000], &[1]);
    assert_eq!(near.used_ahead, 1, "a leaf of an unknown batch was used");

    let root = tree;
    drop(e);
    let e = Engine::open(
        dir.path(),
        crate::test_support::no_flush(),
        512 << 20,
        Arc::new(RecordingSink::default()),
    )
    .unwrap();
    let s = e.store();
    let before = requests();
    assert!(!find_ahead(&s, root, &mut near, &suffix, &far[..100]));
    assert_eq!(requests(), before);
    assert!(e.pool().resident(root.root).is_none());
}

/// #14: the scan keeps its key-space position. After the scan has copied
/// the first leaf, every leaf but the last is emptied and freed, so their
/// ranges join the last leaf (TS-05 Underflow), and a key is inserted
/// there below the keys already returned. The scan, which continues at the
/// first leaf's recorded right link, must not return it: keys come back in
/// strictly ascending order, and the key present for the whole scan once.
#[test]
fn a_scan_skips_keys_inserted_behind_it_into_a_range_freed_pages_gave_away() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let keys: Vec<Vec<u8>> = (0..3000).map(|i| format!("a{i:05}").into_bytes()).collect();
    let v = [7u8; 100];
    let mut batch: Vec<Write<'_>> = keys
        .iter()
        .map(|k| Write {
            tree,
            key: k,
            value: Some(&v),
            stamp: 0,
        })
        .collect();
    batch.push(Write {
        tree,
        key: b"z",
        value: Some(&v),
        stamp: 0,
    });
    s.apply(&batch).unwrap();
    let behind = b"a00000b".to_vec();
    let mut seen: Vec<Vec<u8>> = Vec::new();
    s.scan_prefix(tree, &[], |k, _| {
        if seen.is_empty() {
            let deletes: Vec<Write<'_>> = keys
                .iter()
                .map(|k| Write {
                    tree,
                    key: k,
                    value: None,
                    stamp: 0,
                })
                .collect();
            s.apply(&deletes).unwrap();
            put(&s, tree, &behind, &v);
        }
        seen.push(k.to_vec());
        true
    })
    .unwrap();
    assert!(
        seen.windows(2).all(|w| w[0] < w[1]),
        "scan not strictly ascending"
    );
    assert_eq!(seen.iter().filter(|k| k.as_slice() == b"z").count(), 1);
    assert!(
        seen.len() > 1 && seen.len() < keys.len(),
        "the first leaf was copied"
    );
    assert_check_ok(&s);
}

#[test]
fn directory_maps_tree_ids_to_roots_and_survives_reopen() {
    for dir in test_dirs() {
        let e = engine(dir.path(), 16 << 20);
        let s = e.store();
        // Create made the catalog's trees (TS-17 Creation).
        let first = crate::catalog::CREATED_TREES + 1;
        let trees: Vec<Tree> = (0..300).map(|_| s.create_tree().unwrap()).collect();
        for (i, t) in trees.iter().enumerate() {
            assert_eq!(t.id(), i as u64 + first);
            put(&s, *t, b"k", &t.id().to_le_bytes());
            assert_eq!(s.tree(t.id()).unwrap(), Some(*t));
        }
        assert_eq!(s.tree(first + 300).unwrap(), None);
        assert_check_ok(&s);
        e.pool().write_dirty().unwrap();
        e.data().sync().unwrap();
        drop(e);
        let e = Engine::open(
            dir.path(),
            crate::test_support::no_flush(),
            16 << 20,
            Arc::new(RecordingSink::default()),
        )
        .unwrap();
        let s = e.store();
        let mut out = Vec::new();
        for t in &trees {
            assert_eq!(s.tree(t.id()).unwrap(), Some(*t));
            assert!(s.get(*t, b"k", &mut out).unwrap());
            assert_eq!(out, t.id().to_le_bytes());
        }
        assert_eq!(s.create_tree().unwrap().id(), first + 300);
        let r = assert_check_ok(&s);
        assert_eq!(r.trees.len() as u64, 302 + crate::catalog::CREATED_TREES);
    }
}

#[test]
fn a_failure_after_the_first_change_makes_the_database_unusable() {
    for dir in test_dirs() {
        let e = engine(dir.path(), 16 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        put(&s, tree, b"a", b"1");
        // Corrupt the root leaf in the pool: the next put fails mid-batch.
        {
            let pin = e.pool().fetch(tree.root()).unwrap();
            let mut g = pin.write().unwrap();
            g[26] = 0xFF; // entry count
        }
        let r = s.apply(&[Write {
            tree,
            key: b"b",
            value: Some(b"2"),
            stamp: 0,
        }]);
        assert!(matches!(r, Err(Error::Corruption(_))), "{r:?}");
        assert!(matches!(e.check(), Err(Error::Unusable)));
    }
}

/// rmp #460: an integer of ten bytes whose last one holds more than the
/// highest bit is corruption, not the integer without the bits above 64.
#[test]
fn a_stamp_of_more_than_64_bits_is_corruption() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    s.apply(&[Write {
        tree,
        key: b"a",
        value: Some(b"1"),
        stamp: u64::MAX,
    }])
    .unwrap();
    let mut out = Vec::new();
    assert!(s.get(tree, b"a", &mut out).unwrap());
    {
        let pin = e.pool().fetch(tree.root()).unwrap();
        let mut g = pin.write().unwrap();
        let stamp = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1];
        let at = g.windows(10).position(|w| w == stamp).unwrap();
        g[at + 9] = 3;
    }
    let r = s.get(tree, b"a", &mut out);
    assert!(matches!(r, Err(Error::Corruption(_))), "{r:?}");
}

/// B-link recovery, deterministically: a reader that reaches a page
/// through a pointer read before a split (the left half) or before a
/// delete (a page since marked deleted) still finds every key by moving
/// right. A `Tree` handle rooted at that page stands for the stale
/// pointer.
#[test]
fn stale_descents_recover_by_moving_right() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let key = |i: u64| adj_key(i, 0, 0, i, i);
    let v = [1u8; 100];
    for i in (0..4000).step_by(2) {
        put(&s, tree, &key(i), &v);
    }
    let leaf_of = |k: &[u8]| {
        let mut p = tree.root();
        loop {
            let pin = s.pool.fetch(p).unwrap();
            let g = pin.read().unwrap();
            if node::level(&g) == 0 {
                return p;
            }
            p = node::inner_child(&g, k).unwrap().1;
        }
    };
    let mut out = Vec::new();
    // Split: remember the leaf holding key 2000, then fill it until it
    // splits more than once.
    let l = leaf_of(&key(2000));
    for i in (1001..3001).step_by(2) {
        put(&s, tree, &key(i), &v);
    }
    assert_ne!(leaf_of(&key(2999)), l, "the leaf did not split");
    let stale = Tree::new(tree.id(), l);
    for i in 2000..3001 {
        assert!(
            s.get(stale, &key(i), &mut out).unwrap(),
            "key {i} lost after a split"
        );
    }
    let from_stale: Vec<_> = scan(&s, stale, &[]).into_iter().map(|(k, _)| k).collect();
    let all: Vec<_> = scan(&s, tree, &[]).into_iter().map(|(k, _)| k).collect();
    assert!(all.ends_with(&from_stale) && from_stale.len() > all.len() / 2);
    // Delete: empty a leaf in the middle; it is freed and marked deleted.
    let d = leaf_of(&key(1500));
    let doomed: Vec<Vec<u8>> = scan(&s, tree, &[])
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| leaf_of(k) == d)
        .collect();
    // A reader registered before the delete keeps the page from reuse.
    let reader = s.reader();
    for k in &doomed {
        s.apply(&[Write {
            tree,
            key: k,
            value: None,
            stamp: 0,
        }])
        .unwrap();
    }
    {
        let pin = s.pool.fetch(d).unwrap();
        assert!(
            node::is_deleted(&pin.read().unwrap()),
            "the emptied leaf was not freed"
        );
    }
    let stale = Tree::new(tree.id(), d);
    let after = key(u64::from_be_bytes(doomed.last().unwrap()[..8].try_into().unwrap()) + 1);
    assert!(
        s.get(stale, &after, &mut out).unwrap(),
        "key right of a deleted page lost"
    );
    assert!(!s.get(stale, &doomed[0], &mut out).unwrap());
    // A key of the deleted page's range, put again, now lives in its right
    // sibling, below the deleted page's high key.
    put(&s, tree, &doomed[0], b"again");
    assert!(
        s.get(stale, &doomed[0], &mut out).unwrap(),
        "key moved right of a deleted page lost"
    );
    assert_eq!(out, b"again");
    drop(reader);
    assert_check_ok(&s);
}

/// TS-05 Underflow: emptying the key range of an inner page frees its
/// leaves and then the inner page with its last leaf, as one chain; the
/// last child of a parent stays; the height never decreases.
#[test]
fn emptying_a_subtree_frees_its_inner_pages() {
    let dir = &test_dirs()[0];
    let e = engine(dir.path(), 32 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let v = [7u8; 200];
    let keys: Vec<Vec<u8>> = (0..60_000u64).map(|i| adj_key(i, 0, 0, i, i)).collect();
    for chunk in keys.chunks(1000) {
        let batch: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: Some(&v),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    }
    let before = assert_check_ok(&s);
    let b = tree_stats(&before, tree.id()).clone();
    assert_eq!(b.height, 3);
    // The range of the root's second child.
    let (lo, hi) = {
        let pin = s.pool.fetch(tree.root()).unwrap();
        let mut pv = node::Pivots::default();
        node::inner_decode(&pin.read().unwrap(), &mut pv).unwrap();
        assert!(pv.len() >= 2, "root has {} keys", pv.len());
        (pv.key(0).to_vec(), pv.key(1).to_vec())
    };
    let doomed: Vec<&Vec<u8>> = keys.iter().filter(|k| **k >= lo && **k < hi).collect();
    for chunk in doomed.chunks(500) {
        let batch: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: None,
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    }
    let after = assert_check_ok(&s);
    let a = tree_stats(&after, tree.id());
    assert_eq!(a.height, 3, "the height decreased");
    assert_eq!(a.inner, b.inner - 1, "the inner page was not freed");
    assert!(a.leaves < b.leaves);
    assert_eq!(a.entries, (keys.len() - doomed.len()) as u64);
    let mut out = Vec::new();
    assert!(!s.get(tree, doomed[0], &mut out).unwrap());
    assert!(s.get(tree, &keys[0], &mut out).unwrap());
    let first_after = keys.iter().find(|k| **k >= hi).unwrap();
    assert!(s.get(tree, first_after, &mut out).unwrap());
    // The freed range takes keys again, now through its right neighbour.
    put(&s, tree, doomed[0], b"back");
    assert!(s.get(tree, doomed[0], &mut out).unwrap());
    assert_check_ok(&s);
}

/// Audit M1 (TS-16 step 6 undo, item 3): a second undo while a fence is in
/// force keeps the first undo's pages fenced and waits for the readers of
/// the later undo, which started no later than those of the first.
#[test]
fn a_second_undo_extends_the_reuse_fence() {
    use super::write::extend_fence;
    let mut fence = None;
    extend_fence(&mut fence, 7, &[]);
    assert!(fence.is_none(), "an undo that took no page sets no fence");
    extend_fence(&mut fence, 7, &[10, 11]);
    extend_fence(&mut fence, 9, &[12]);
    let (batch, pages) = fence.clone().unwrap();
    assert_eq!(batch, 9);
    assert_eq!(pages, [10, 11, 12].into_iter().collect());
    extend_fence(&mut fence, 8, &[11, 13]);
    let (batch, pages) = fence.unwrap();
    assert_eq!(batch, 9, "the higher batch number is kept");
    assert_eq!(pages, [10, 11, 12, 13].into_iter().collect());
}

/// AUDIT E (re-audit 2026-10-03, D1 follow-up; TS-16 step 6 undo, item 3).
/// The D1 fix keeps the batch's image only for a taken page that was not
/// in the pool (`Saved::Absent`, `PinnedPage::undo_keep`). A taken page
/// that was in the pool (`Saved::Copy` in `PageWriter::create`) gets its
/// image from before the batch back, although it is free before and after
/// the batch. A page freed by an earlier commit usually is in the pool. A
/// reader that read the undone batch's link to it (here: the leaf entry of
/// "x" and its first overflow page) then reads the freed page of another
/// tree: corruption, and the unusable latch, after a mere ENOSPC or memory
/// limit (FR-REC-007).
#[test]
fn audit_a_resident_free_page_taken_by_an_undone_batch_stays_readable() {
    use crate::storage::error::Error;
    use crate::tx::commit::Ids;
    use crate::tx::commit::tests::fault;
    let dir = &test_dirs()[0];
    let fault = fault();
    let e = Engine::create(
        dir.path(),
        fault.clone(),
        32 << 20,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
    )
    .unwrap();
    let trees = e.create_trees(2).unwrap();
    let (t1, t2) = (trees[0], trees[1]);
    let w = |tree, key: &'static [u8], value: Option<&'static [u8]>| Write {
        tree,
        key,
        value,
        stamp: 0,
    };
    let other: &'static [u8] = Box::leak(vec![5u8; 100_000].into_boxed_slice());
    e.commit(&[w(t2, b"big", Some(other))], Ids::default())
        .unwrap();
    e.commit(&[w(t2, b"big", None)], Ids::default()).unwrap();
    let c0 = e
        .store()
        .lock()
        .free_list()
        .pages()
        .next()
        .expect("freed pages");
    {
        let (pin, _) = e
            .pool()
            .resident(c0)
            .expect("precondition: freed page in the pool");
        assert_eq!(crate::storage::page::tree(&pin.read().unwrap()), t2.id());
    }
    // B: "x" takes the freed pages of t2 (FIFO), "y" overruns the reserve.
    let unused = e.data().unused_pages();
    let x: &'static [u8] = Box::leak(vec![8u8; 100_000].into_boxed_slice());
    let y: &'static [u8] = Box::leak(vec![9u8; ((unused + 64) * 8192) as usize].into_boxed_slice());
    fault.set_space(0);
    e.core().skip_reserve.store(true, Ordering::Relaxed);
    let r = e.commit(
        &[w(t1, b"x", Some(x)), w(t1, b"y", Some(y))],
        Ids::default(),
    );
    e.core().skip_reserve.store(false, Ordering::Relaxed);
    fault.set_space(u64::MAX);
    assert!(
        r.as_ref()
            .is_err_and(|e| e.is_no_space() || matches!(e, Error::MemoryLimit { .. })),
        "{r:?}"
    );
    assert!(
        e.check().is_ok(),
        "precondition: the undo left the database usable"
    );
    // The reader that read "x"'s entry (length, first page c0) during B.
    let mut out = Vec::new();
    let read = e.store().read_overflow(t1, x.len() as u64, c0, &mut out);
    let health = e.check();
    assert!(
        health.is_ok(),
        "an ENOSPC undo left the database unusable once a reader followed the undone \
         batch's link to page {c0}: read = {read:?}, check = {health:?}"
    );
}

/// Keys a scan would pass from leaf `page` on, at or above `from`, as a
/// reader that reached `page` by a right link does (TS-06).
fn scan_from(s: &Store<'_>, tree: Tree, mut page: u64, from: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut from = from.to_vec();
    let mut copied = Copied::default();
    let mut key_buf = Vec::new();
    let mut out = Vec::new();
    loop {
        let pin = s.pool.fetch(page)?;
        let g = pin.read()?;
        if crate::storage::page::page_type(&g) != Some(crate::storage::page::PageType::Leaf)
            || crate::storage::page::tree(&g) != tree.id()
        {
            return Err(s.corrupt(page, "not a leaf of this tree"));
        }
        let next = copied
            .take(&g, &mut from, &[], &mut key_buf)
            .ok_or_else(|| s.corrupt(page, "malformed leaf"))?;
        out.extend((0..copied.len()).map(|i| copied.get(i).0.to_vec()));
        match next {
            Some(p) => page = p,
            None => return Ok(out),
        }
    }
}

/// Finding E, same-tree variant (TS-16 step 6 undo, item 3). An undone
/// batch splits leaf L into a resident free page R that was a deleted leaf
/// of the same tree, whose stale right link points far to the right. A
/// reader that read the batch's L moves right to R from the separator. It
/// must find the batch's image of R and pass every committed key from the
/// separator on, exactly once; R's older image would silently skip every
/// key up to the end of its stale link.
#[test]
fn a_reader_moving_right_into_a_split_page_of_an_undone_batch_misses_no_key() {
    use crate::storage::error::Error;
    use crate::tx::commit::Ids;
    use crate::tx::commit::tests::fault;
    let dir = &test_dirs()[0];
    let fault = fault();
    let e = Engine::create(
        dir.path(),
        fault.clone(),
        32 << 20,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
    )
    .unwrap();
    let tree = e.create_trees(1).unwrap()[0];
    let keys: Vec<Vec<u8>> = (0..2000).map(|i| format!("k{i:05}").into_bytes()).collect();
    let v = [1u8; 100];
    for chunk in keys.chunks(200) {
        let batch: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: Some(&v),
                stamp: 0,
            })
            .collect();
        e.commit(&batch, Ids::default()).unwrap();
    }
    // Empty the leaves of k01500..k01799: freed, marked deleted, in the pool.
    let gone = &keys[1500..1800];
    let batch: Vec<Write<'_>> = gone
        .iter()
        .map(|k| Write {
            tree,
            key: k,
            value: None,
            stamp: 0,
        })
        .collect();
    e.commit(&batch, Ids::default()).unwrap();
    let committed: Vec<Vec<u8>> = keys.iter().filter(|k| !gone.contains(k)).cloned().collect();
    let r = e.store().lock().free_list().pages().next().expect("freed");
    {
        let (pin, _) = e.pool().resident(r).expect("precondition: in the pool");
        let g = pin.read().unwrap();
        assert!(node::is_deleted(&g) && crate::storage::page::tree(&g) == tree.id());
    }
    // The batch: a 2 000-byte value splits the full leaf of k00100 into R;
    // the second value overruns the reserve.
    let split: &[u8] = b"k00100x";
    let wide = [2u8; 2000];
    let huge = vec![9u8; ((e.data().unused_pages() + 64) * 8192) as usize];
    fault.set_space(0);
    e.core().skip_reserve.store(true, Ordering::Relaxed);
    let res = e.commit(
        &[
            Write {
                tree,
                key: split,
                value: Some(&wide),
                stamp: 0,
            },
            Write {
                tree,
                key: b"y",
                value: Some(&huge),
                stamp: 0,
            },
        ],
        Ids::default(),
    );
    e.core().skip_reserve.store(false, Ordering::Relaxed);
    fault.set_space(u64::MAX);
    assert!(
        res.as_ref()
            .is_err_and(|e| e.is_no_space() || matches!(e, Error::MemoryLimit { .. })),
        "{res:?}"
    );
    let s = e.store();
    let got = scan_from(&s, tree, r, b"k00100").unwrap();
    // The same put, now committed, splits the same leaf the same way: its
    // high key is the separator the reader started from, and R its right.
    e.commit(
        &[Write {
            tree,
            key: split,
            value: Some(&wide),
            stamp: 0,
        }],
        Ids::default(),
    )
    .unwrap();
    let (sep, right) = s
        .at_leaf(tree, b"k00100", |p, _| {
            Ok((node::high_key(p).unwrap().to_vec(), node::right(p)))
        })
        .unwrap();
    assert_eq!(right, r, "precondition: the split took page R");
    let want: Vec<&Vec<u8>> = committed.iter().filter(|k| **k >= sep).collect();
    let got: Vec<&Vec<u8>> = got
        .iter()
        .filter(|k| k.as_slice() != split && **k >= sep)
        .collect();
    assert!(
        got == want,
        "the reader missed or repeated committed keys: got {} from {:?}, want {} from {:?}",
        got.len(),
        got.first().map(|k| String::from_utf8_lossy(k)),
        want.len(),
        want.first().map(|k| String::from_utf8_lossy(k)),
    );
    assert_check_ok(&s);
}

lpg_test! {
    /// TS-06 field-delta leaves in a whole tree (rmp #32): a tree created with
    /// [`Keys::Fields`] answers exactly as a tree of prefix leaves for the same
    /// seeded batches of adjacency-key puts and deletes, through leaf splits,
    /// freed leaves and a reopen, and both pass the integrity check.
    fn a_field_delta_tree_answers_like_a_prefix_tree(ctx) {
        use crate::storage::graph::{Adj, adj_key};
        let seed = ctx.seed_text();
        let mut rng = ctx.stream("batches");
        let dir = test_dirs().remove(0);
        let e = engine(dir.path(), 16 << 20);
        let (fields, prefix) = {
            let s = e.store();
            let new = [
                NewTree {
                    id: s.draw_tree_id(),
                    keys: Keys::Fields,
                },
                NewTree {
                    id: s.draw_tree_id(),
                    keys: Keys::Prefix,
                },
            ];
            let mut st = s.lock();
            let t = s.apply_batch_new(&mut st, None, &[], &new).unwrap();
            (t[0], t[1])
        };
        let mut m = Model::new();
        let key = |rng: &mut ChaCha8Rng| {
            adj_key(Adj {
                node: rng.random_range(0..40),
                dir: rng.random_range(0..3),
                ty: rng.random_range(0..3),
                nbr: rng.random_range(0..400),
                edge: rng.random_range(0..100_000),
            })
            .to_vec()
        };
        let compare = |e: &Engine, m: &Model, rng: &mut ChaCha8Rng| {
            let s = e.store();
            let want = model_scan(m, b"");
            assert!(scan(&s, fields, b"") == want, "seed {seed}");
            assert!(scan(&s, prefix, b"") == want, "seed {seed}");
            for _ in 0..8 {
                let p = rng.random_range(0..40u64).to_be_bytes();
                assert!(scan(&s, fields, &p) == model_scan(m, &p), "seed {seed}");
            }
        };
        for round in 0..60 {
            let mut batch: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
            for _ in 0..200 {
                let k = if !m.is_empty() && rng.random_range(0..3) == 0 {
                    let n = rng.random_range(0..m.len());
                    m.keys().nth(n).unwrap().clone()
                } else {
                    key(&mut rng)
                };
                // Deletes thin the tree out in later rounds, freeing leaves.
                let delete = rng.random_range(0..10) < if round < 40 { 2 } else { 8 };
                batch.retain(|(x, _)| *x != k);
                batch.push((k, (!delete).then(Vec::new)));
            }
            for (k, v) in &batch {
                match v {
                    Some(v) => m.insert(k.clone(), v.clone()),
                    None => m.remove(k),
                };
            }
            for tree in [fields, prefix] {
                let writes: Vec<Write<'_>> = batch
                    .iter()
                    .map(|(k, v)| Write {
                        tree,
                        key: k,
                        value: v.as_deref(),
                        stamp: 0,
                    })
                    .collect();
                e.store().apply(&writes).unwrap();
            }
            if round % 10 == 9 {
                compare(&e, &m, &mut rng);
            }
        }
        let r = assert_check_ok(&e.store());
        let (tf, tp) = (tree_stats(&r, fields.id()), tree_stats(&r, prefix.id()));
        assert!(tf.leaves > 1 && tp.leaves > 1, "precondition: leaves split");
        // Every leaf of each tree, split ones included, keeps its tree's form.
        for (tree, want) in [(fields, Keys::Fields), (prefix, Keys::Prefix)] {
            let mut p = tree.root();
            loop {
                let pin = e.pool().fetch(p).unwrap();
                let g = pin.read().unwrap();
                if node::level(&g) == 0 {
                    break;
                }
                p = node::leftmost(&g);
            }
            let mut leaves = 0;
            while p != node::NONE {
                let pin = e.pool().fetch(p).unwrap();
                let g = pin.read().unwrap();
                assert_eq!(node::keys(&g), want, "leaf {p} of tree {}", tree.id());
                leaves += 1;
                p = node::right(&g);
            }
            assert!(leaves > 1);
        }
        e.close().unwrap();
        let e = Engine::open(
            dir.path(),
            crate::test_support::no_flush(),
            16 << 20,
            Arc::new(RecordingSink::default()),
        )
        .unwrap();
        compare(&e, &m, &mut rng);
        assert_check_ok(&e.store());
    }
}

/// rmp #75 and #80, TS-05 Key size (format version 2): a stamped write's
/// key is at most 1 000 bytes, so that a version entry (base key and 8
/// bytes) and its garbage entry (16 more bytes) fit the 1 024-byte limit.
/// A 1 001-byte stamped key fails the whole batch with `InvalidArgument`
/// and changes nothing; 1 000 bytes stamped and 1 024 bytes unstamped are
/// accepted, and a version entry of the 1 000-byte key and its garbage
/// entry are written.
#[test]
fn a_stamped_key_of_1_001_bytes_fails_with_invalid_argument() {
    let dir = crate::test_support::graph_dir();
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let (k1001, k1000, k1024) = (vec![1u8; 1001], vec![2u8; 1000], vec![3u8; 1024]);
    let write = |key, stamp| Write {
        tree,
        key,
        value: Some(b"v"),
        stamp,
    };
    assert_eq!(MAX_STAMPED_KEY, 1000);
    let before = (e.data().page_count(), s.check().unwrap().trees);
    let r = s.apply(&[write(b"ok".as_slice(), 5), write(&k1001, 5)]);
    assert!(matches!(r, Err(Error::InvalidArgument(_))), "{r:?}");
    let mut out = Vec::new();
    assert!(
        !s.get(tree, b"ok", &mut out).unwrap(),
        "batch was partly applied"
    );
    assert_eq!((e.data().page_count(), s.check().unwrap().trees), before);
    s.apply(&[write(&k1000, 5), write(&k1024, 0)]).unwrap();
    assert!(s.get(tree, &k1000, &mut out).unwrap());
    assert!(s.get(tree, &k1024, &mut out).unwrap());
    // A put over the 1 000-byte key keeps a 1 008-byte version entry,
    // whose garbage key has 1 024 bytes.
    s.apply(&[write(&k1000, 6)]).unwrap();
    let g = s
        .trees
        .garbage()
        .expect("the garbage tree is known after open");
    let gkey = crate::storage::btree::garbage_key(
        6,
        tree.id(),
        &crate::storage::btree::version_key(&k1000, 6),
    );
    assert_eq!(gkey.len(), 1024);
    assert!(s.get(g, &gkey, &mut out).unwrap());
    e.check().unwrap();
    assert_check_ok(&s);
}

/// rmp #77, TS-06 Version entries, at the tree level: stamped puts of one
/// key at 5, 7 and 9, the value at 7 in an overflow chain, between two
/// neighbours. The replaced entries are version entries right after the
/// key, newest first, with stamps `(created, replacing commit)`; raw scans
/// skip them; a snapshot read and a snapshot scan return the entry each
/// snapshot sees, also when the scan starts inside the versions or ends
/// before them. The integrity check passes, and reports each version entry
/// whose current entry an unstamped delete removed.
#[test]
fn version_entries_follow_their_key_and_snapshot_reads_pick_the_visible_one() {
    let dir = crate::test_support::graph_dir();
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let big = vec![7u8; 5000];
    let values: [(u64, &[u8]); 3] = [(5, b"v5"), (7, &big), (9, b"v9")];
    let write = |key, value, stamp| Write {
        tree,
        key,
        value,
        stamp,
    };
    s.apply(&[
        write(b"j1".as_slice(), Some(b"J".as_slice()), 1),
        write(b"l1", Some(b"L"), 1),
    ])
    .unwrap();
    for (ts, v) in values {
        s.apply(&[write(b"k1", Some(v), ts)]).unwrap();
    }
    let mut all = Vec::new();
    s.scan_prefix_all(tree, b"", |k, v, st| {
        all.push((k.to_vec(), v.to_vec(), st));
        true
    })
    .unwrap();
    let st = |created, deleted, version| Stamps {
        created,
        deleted,
        version,
    };
    assert_eq!(
        all,
        vec![
            (b"j1".to_vec(), b"J".to_vec(), st(1, 0, false)),
            (b"k1".to_vec(), b"v9".to_vec(), st(9, 0, false)),
            (version_key(b"k1", 9), big.clone(), st(7, 9, true)),
            (version_key(b"k1", 7), b"v5".to_vec(), st(5, 7, true)),
            (b"l1".to_vec(), b"L".to_vec(), st(1, 0, false)),
        ]
    );
    assert_eq!(
        scan(&s, tree, b""),
        vec![
            (b"j1".to_vec(), b"J".to_vec()),
            (b"k1".to_vec(), b"v9".to_vec()),
            (b"l1".to_vec(), b"L".to_vec()),
        ]
    );
    let seen = |snap: u64| -> Option<Vec<u8>> {
        values
            .iter()
            .rev()
            .find(|(ts, _)| *ts <= snap)
            .map(|(_, v)| v.to_vec())
    };
    for snap in 1..=10 {
        let mut out = Vec::new();
        let got = s
            .get_visible(tree, b"k1", snap, &mut out)
            .unwrap()
            .map(|_| out);
        assert_eq!(got, seen(snap), "snapshot {snap}");
        let visible = |lo: &[u8], hi: Option<&[u8]>| {
            let mut out = Vec::new();
            let passed = s
                .scan_range_visible(tree, lo, hi, snap, |k, v, _| {
                    out.push((k.to_vec(), v.to_vec()));
                    true
                })
                .unwrap();
            (out, passed)
        };
        let mut want = vec![(b"j1".to_vec(), b"J".to_vec())];
        want.extend(seen(snap).map(|v| (b"k1".to_vec(), v)));
        want.push((b"l1".to_vec(), b"L".to_vec()));
        let n = want.len();
        assert_eq!(visible(b"", None), (want.clone(), 3), "snapshot {snap}");
        assert_eq!(
            visible(b"k1", Some(b"l1")).0,
            want[1..n - 1],
            "snapshot {snap}"
        );
        assert_eq!(visible(b"k1\0", None).0, want[n - 1..], "snapshot {snap}");
    }
    assert_check_ok(&s);
    s.apply(&[write(b"k1", None, 0)]).unwrap();
    let mut r = s.check().unwrap();
    // The entries carry stamps of their own, above the last commit.
    r.problems.retain(|p| !p.contains("after the last commit"));
    assert_eq!(r.problems.len(), 2, "{:#?}", r.problems);
    assert!(
        r.problems
            .iter()
            .all(|p| p.contains("has no current entry for its base key")),
        "{:#?}",
        r.problems
    );
}

lpg_test! {
    /// rmp #500: a leaf keeps the stamps at or below the freeze horizon
    /// until it is full, and that changes no entry, no page and no split.
    /// Two databases run the same batches of stamped and unstamped puts,
    /// deletes and delete stamps under rising horizons, many on the same
    /// leaves, one dropping the stamps at every change of a leaf
    /// ([`with_eager_freeze`]). After each batch every page that is not a
    /// leaf is equal byte for byte, and every leaf holds the same entries,
    /// values and right link, but for creation stamps at or below the
    /// horizon, which both read as none.
    fn keeping_frozen_stamps_changes_no_entry_and_no_split(ctx) {
        use crate::tx::commit::Ids;
        let dirs = [ctx.temp_dir().join("keep"), ctx.temp_dir().join("drop")];
        let es: Vec<Engine> = dirs
            .iter()
            .map(|d| {
                std::fs::create_dir_all(d).unwrap();
                Engine::create_tuned(
                    d,
                    crate::test_support::no_flush(),
                    64 << 20,
                    crate::test_support::OWNER,
                    Arc::new(RecordingSink::default()),
                    crate::tx::tests::tuning(),
                )
                .unwrap()
            })
            .collect();
        let tree = es[0].create_trees(1).unwrap()[0];
        assert_eq!(es[1].create_trees(1).unwrap()[0], tree);
        let keys: Vec<Vec<u8>> = (0..400u32).map(|i| format!("k{i:05}").into_bytes()).collect();
        let values: Vec<Vec<u8>> = (0..40).map(|i| vec![i as u8; i * 5]).collect();
        let mut rng = ctx.stream("batches");
        // 0 absent, 1 live, 2 delete-stamped; each batch writes a key once.
        let mut state = vec![0u8; keys.len()];
        // The last commit timestamp: the stamps of a batch are its own.
        let mut ts = es[0].store().lock().log_ref().counters.commit_ts;
        let first_ts = ts;
        let (mut freeze, mut kept, mut splits) = (0, 0u32, 0);
        for b in 0..160 {
            // A run of neighbouring keys, so that one leaf takes several
            // changes in the batch.
            let first = rng.random_range(0..keys.len() - 60);
            let mut batch = Vec::new();
            let mut next = state.clone();
            for i in first..first + rng.random_range(1..60) {
                if rng.random_bool(0.3) {
                    continue;
                }
                let stamp = ts + 1;
                let (value, stamp, after) = match (rng.random_range(0..10), state[i]) {
                    (0..=3, _) => (Some(values[rng.random_range(0..values.len())].as_slice()), stamp, 1),
                    (4..=6, _) => (Some(values[rng.random_range(0..values.len())].as_slice()), 0, 1),
                    (7, 1 | 2) => (None, 0, 0),
                    (8 | 9, 1) => (None, stamp, 2),
                    _ => continue,
                };
                next[i] = after;
                batch.push(Write {
                    tree,
                    key: &keys[i],
                    value,
                    stamp,
                });
            }
            if ts > first_ts && rng.random_bool(0.7) {
                freeze = rng.random_range(freeze.max(1)..=ts);
            }
            let mut got = Vec::new();
            for (e, eager) in es.iter().zip([false, true]) {
                let c = with_eager_freeze(eager, || {
                    e.commit_latched(e.store().lock(), Ids::default(), |store, st, wal, _| {
                        st.set_freeze_horizon(freeze);
                        let r = store.apply_batch(st, Some(wal), &batch, 0);
                        st.set_freeze_horizon(0);
                        r
                    })
                    .unwrap()
                    .commit_ts
                });
                got.push(c);
            }
            assert_eq!(got[0], got[1], "batch {b}");
            assert_eq!(got[0], ts + 1, "batch {b}: the stamps are the commit's");
            ts = got[0];
            state = next;
            let n = es[0].data().page_count();
            assert_eq!(n, es[1].data().page_count(), "batch {b}");
            for p in 1..n {
                let page = |e: &Engine| {
                    e.pool()
                        .resident(p)
                        .map(|(pin, _)| pin.read().unwrap().to_vec())
                };
                let (a, s) = (page(&es[0]), page(&es[1]));
                if let (Some(a), Some(s)) = (&a, &s) {
                    if page::page_type(a) == Some(PageType::Leaf) && page::tree(a) == tree.id() {
                        let entries = |page: &[u8], kept: &mut u32| {
                            let (mut buf, mut out) = (Vec::new(), Vec::new());
                            node::leaf_for_each_from(page, &[], &mut buf, |k, v, mut st| {
                                if st.created != 0 && st.created <= freeze {
                                    (st.created, *kept) = (0, *kept + 1);
                                }
                                out.push((k.to_vec(), format!("{v:?} {st:?}")));
                                true
                            })
                            .unwrap();
                            (out, node::right(page), node::high_key(page).map(<[u8]>::to_vec))
                        };
                        let none = &mut 0;
                        assert_eq!(entries(a, &mut kept), entries(s, none), "batch {b} page {p}");
                        splits = splits.max(p);
                    } else {
                        assert!(a[4..] == s[4..], "batch {b}: page {p} differs");
                    }
                } else {
                    assert_eq!(a.is_some(), s.is_some(), "batch {b}: page {p} residency");
                }
            }
        }
        // No integrity check: an unstamped delete of a key with version
        // entries leaves them without a current entry, as in
        // `version_entries_follow_their_key_and_snapshot_reads_pick_the_visible_one`.
        assert!(kept > 1_000, "only {kept} stamps were kept past the horizon");
        assert!(splits > tree.root + 3, "the leaves never split");
    }
}

/// rmp #229 AC 3: a bulk read takes a ring only for a tree larger than a
/// quarter of the pool's slots (PostgreSQL `initscan`'s `NBuffers / 4`):
/// at a 16 MiB cap (2 048 slots), a tree of a few dozen leaves is read
/// through the pool and one of about 2 000 leaves through a ring; the
/// trees sit well on each side of the threshold.
#[test]
fn a_bulk_read_takes_a_ring_only_above_a_quarter_of_the_pool() {
    let dir = test_dirs().remove(0);
    let e = engine(dir.path(), 16 << 20);
    let s = e.store();
    let value = vec![7u8; 300];
    let fill = |tree: Tree, n: u64| {
        for chunk in (0..n).collect::<Vec<_>>().chunks(1000) {
            let keys: Vec<[u8; 8]> = chunk.iter().map(|i| i.to_be_bytes()).collect();
            let writes: Vec<Write<'_>> = keys
                .iter()
                .map(|k| Write {
                    tree,
                    key: k,
                    value: Some(&value),
                    stamp: 0,
                })
                .collect();
            s.apply(&writes).unwrap();
        }
    };
    let small = s.create_tree().unwrap();
    fill(small, 1_000);
    let large = s.create_tree().unwrap();
    fill(large, 50_000);
    let (small, large) = (
        s.tree(small.id()).unwrap().unwrap(),
        s.tree(large.id()).unwrap().unwrap(),
    );
    let r = assert_check_ok(&s);
    let leaves = |t: Tree| tree_stats(&r, t.id()).leaves;
    let quarter = e.pool().slots() / 4;
    println!(
        "leaves: small {}, large {}; a quarter of the pool {quarter}",
        leaves(small),
        leaves(large)
    );
    assert!(leaves(small) < quarter && leaves(large) > quarter);
    assert!(
        !s.bulk_ring(small).unwrap(),
        "the small tree through the pool"
    );
    assert!(s.bulk_ring(large).unwrap(), "the large tree through a ring");
}

/// How [`damage_chain`] damages the overflow chain of a value.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ChainDamage {
    /// The first page links to itself.
    SelfCycle,
    /// The second page links back to the first.
    TwoPageCycle,
    /// The chain is whole.
    None,
}

/// The value of [`damaged_chain`]: an overflow chain of five pages.
const CHAIN_VALUE: usize = 4 * node::OVERFLOW_CAP + 100;

/// A database whose tree holds `big`, a value on an overflow chain damaged
/// as `how`, whose leaf stores the length `len`.
fn damaged_chain(dir: &std::path::Path, how: ChainDamage, len: u64) -> (Engine, Tree) {
    let e = engine(dir, 32 << 20);
    crate::tx::tests::pause_gc(&e);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    put(&s, tree, b"big", &vec![7u8; CHAIN_VALUE]);
    let first = {
        let pin = e.pool().fetch(tree.root()).unwrap();
        let mut g = pin.write().unwrap();
        let mut es = node::Entries::default();
        node::leaf_decode(&g, 0, &mut es).unwrap();
        let node::Value::Overflow { first, .. } = es.value(0) else {
            panic!("precondition: the value has an overflow chain");
        };
        let mut damaged = node::Entries::default();
        damaged.push(b"big", node::Value::Overflow { len, first });
        let at = node::Place {
            tree: tree.id(),
            level: 0,
            high_key: None,
            right: node::NONE,
        };
        let n = damaged.len();
        let mut enc = node::Encoder::default();
        assert!(node::write_leaf(&mut g, at, &damaged, 0..n, &mut enc));
        first
    };
    let relink = |p: u64, to: u64| {
        let pin = e.pool().fetch(p).unwrap();
        let mut g = pin.write().unwrap();
        let data = node::overflow(&g).unwrap().1.to_vec();
        node::write_overflow(&mut g, tree.id(), to, &data);
    };
    match how {
        ChainDamage::SelfCycle => relink(first, first),
        ChainDamage::TwoPageCycle => {
            let second = {
                let pin = e.pool().fetch(first).unwrap();
                let g = pin.read().unwrap();
                node::overflow(&g).unwrap().0
            };
            relink(second, first);
        }
        ChainDamage::None => {}
    }
    (e, tree)
}

/// rmp #397: an overflow chain that comes back to one of its pages, and a
/// stored length the chain does not have, up to one no memory could hold,
/// are corruption for every path that walks a chain: a read, the free of a
/// deleted and of a replaced value, the free of a dropped tree and the
/// replacement of a tree's pages by a bulk build. Each ends within
/// 16 MiB of heap; before the fix a cycle made the read grow its buffer,
/// and the frees go round, without end.
#[test]
fn a_damaged_overflow_chain_is_corruption_in_bounded_memory() {
    const PATHS: [&str; 5] = ["read", "delete", "replace", "drop", "rebuild"];
    let whole = CHAIN_VALUE as u64;
    let cases = [
        (ChainDamage::SelfCycle, whole),
        (ChainDamage::SelfCycle, 1 << 40),
        (ChainDamage::TwoPageCycle, whole),
        (ChainDamage::TwoPageCycle, 1 << 40),
        (ChainDamage::None, 1 << 40),
        // Shorter by a page than its chain.
        (ChainDamage::None, whole - node::OVERFLOW_CAP as u64),
    ];
    let all = cases.iter().flat_map(|&c| PATHS.map(|p| (c, p)));
    // A length wrong within its last page needs the same pages: a free
    // takes the right ones, and only a read meets the difference.
    let within = [((ChainDamage::None, whole + 1), "read")];
    for ((how, len), path) in all.chain(within) {
        let what = format!("{how:?}, stored length {len}, {path}");
        let dir = crate::test_support::graph_dir();
        let (e, tree) = damaged_chain(dir.path(), how, len);
        let s = e.store();
        if path == "drop" {
            let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
            tx.drop_tree(tree).unwrap();
            tx.commit().unwrap();
        }
        let write = |value| {
            s.apply(&[Write {
                tree,
                key: b"big",
                value,
                stamp: 0,
            }])
            .map(drop)
        };
        let mut r = Ok(());
        let heap = allocation_counter::measure(|| {
            r = match path {
                "read" => s.get(tree, b"big", &mut Vec::new()).map(drop),
                "delete" => write(None),
                "replace" => write(Some(b"small")),
                "drop" => crate::tx::gc::pass(e.core()).map(drop),
                _ => {
                    let mut empty = Nothing;
                    e.bulk_build_pages_as(&mut empty, tree.id())
                        .and_then(|b| b.install_replacing(tree, || true))
                        .map(drop)
                }
            };
        });
        assert!(
            matches!(&r, Err(Error::Corruption(m)) if m.contains("overflow")),
            "{what}: {r:?}"
        );
        assert!(e.check().is_err(), "{what}: the database is still usable");
        assert!(
            heap.bytes_max < 16 << 20,
            "{what}: {} bytes of heap",
            heap.bytes_max
        );
    }
}

/// rmp #492: a right-most leaf with a right link, here to itself, and a leaf
/// with a high key and no right link are corruption for each way of reading
/// a range. Before the fix a scan gave the entries of the first without end,
/// and ended at the second without the entries after it.
#[test]
fn a_leaf_whose_links_disagree_is_corruption() {
    for last in [true, false] {
        for scan in [true, false] {
            let what = format!("right-most {last}, scan {scan}");
            let dir = crate::test_support::graph_dir();
            let e = engine(dir.path(), 32 << 20);
            crate::tx::tests::pause_gc(&e);
            let s = e.store();
            let tree = s.create_tree().unwrap();
            let key = |i: u32| i.to_be_bytes();
            let value = [7; 100];
            let keys: Vec<_> = (0..1_000).map(key).collect();
            for k in &keys {
                put(&s, tree, k, &value);
            }
            let at = key(if last { 999 } else { 0 });
            let page = s.at_leaf(tree, &at, |_, page| Ok(page)).unwrap();
            {
                let pin = e.pool().fetch(page).unwrap();
                let mut g = pin.write().unwrap();
                assert!(node::links_agree(&g));
                node::set_right(&mut g, if last { page } else { node::NONE });
            }
            let mut n = 0;
            let r = if scan {
                s.scan_prefix(tree, b"", |_, _| {
                    n += 1;
                    n <= keys.len()
                })
            } else {
                s.scan_leaf_visible(tree, b"", &at, None, u64::MAX - 1, None, |_| true)
                    .map(drop)
            };
            assert!(matches!(r, Err(Error::Corruption(_))), "{what}: {n} {r:?}");
            assert!(e.check().is_err(), "{what}: the database is still usable");
        }
    }
}

/// A source without entries.
struct Nothing;

impl super::bulk::SortedEntries for Nothing {
    fn next_entry(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        Ok(None)
    }
}

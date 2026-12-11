//! The private write-set spill and the large-commit path (TS-14 Private
//! write sets, TS-15 Escalation, TS-16 Large path, design D2, rmp #87).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_LOOKUP_IDS, TokenKind};
use crate::storage::btree::{MAX_STAMPED_KEY, Write};
use crate::storage::fault::{Crash, FaultStorage};
use crate::storage::graph::{Graph, element_key, recount};
use crate::tx::commit::{LargeCrash, REAPPLY_CRASH};
use crate::types::Value;

/// Runs `f` with the write-set quota of this thread's transactions set to
/// `q` bytes ([`FORCED_WS_QUOTA`]).
fn with_quota<T>(q: u64, f: impl FnOnce() -> T) -> T {
    FORCED_WS_QUOTA.with(|c| c.set(Some(q)));
    let r = f();
    FORCED_WS_QUOTA.with(|c| c.set(None));
    r
}

fn graph(tx: &mut Transaction) -> Graph {
    tx.graph(DEFAULT_GRAPH_ID).unwrap()
}

fn assert_whole(e: &Engine, what: &str) {
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{what}: {p:?}");
    assert_eq!(
        e.core().catalog.stats().exact(),
        recount(e.core()).unwrap(),
        "{what}: statistics differ from a recount"
    );
}

/// Files in the database's spill folder.
fn spill_files(dir: &Path) -> usize {
    std::fs::read_dir(dir.join(crate::storage::spill::TMP))
        .map(|r| r.count())
        .unwrap_or(0)
}

/// The nodes of `g` carrying `label`, with their records, as a new
/// transaction sees them.
fn labelled(e: &Engine, label: u64) -> BTreeMap<u64, Vec<(u64, Value)>> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    let mut ids = Vec::new();
    tx.scan_prefix(g.nodes, b"", |k, _| {
        ids.push(u64::from_be_bytes(k.try_into().unwrap()));
        true
    })
    .unwrap();
    let mut out = BTreeMap::new();
    for id in ids {
        let (labels, props) = tx.node(&g, id).unwrap().unwrap();
        if labels.contains(&label) {
            out.insert(id, props);
        }
    }
    tx.commit().unwrap();
    out
}

/// rmp #87 AC 1 and 7: at a 4 MiB cap, a transaction writes 32 MiB of node
/// records (8x the cap). Its write set spills at Q = cap / 8 and compacts
/// to at most 8 runs; it escalates; the commit takes the large path; every
/// node is visible after it, and after a reopen; the spill files are gone;
/// the thread's transient heap through the whole commit stays below the
/// cap (allocation counter).
#[test]
fn a_transaction_writing_eight_times_the_cap_commits_on_the_large_path() {
    const CAP4: u64 = 4 << 20;
    const N: u64 = 8192;
    let (d, e) = db_with_cap(CAP4);
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "Big").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let big = |i: u64| Value::String(format!("{i:08}{}", "x".repeat(4088)).into());
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    let mut ids = Vec::new();
    for i in 0..N {
        ids.push(tx.create_node(&g, &[l], &[(p, big(i))]).unwrap());
    }
    assert!(tx.writes.spilled(), "the write set spilled");
    assert!(
        tx.writes.runs() <= 8,
        "{} runs after compaction",
        tx.writes.runs()
    );
    assert!(e.core().escalations.load(Ordering::Relaxed) >= 1);
    assert!(spill_files(d.path()) > 0);
    let mut r = None;
    let info = allocation_counter::measure(|| r = Some(tx.commit()));
    r.unwrap().unwrap().unwrap();
    let transient = info.bytes_max - info.bytes_current.max(0) as u64;
    println!(
        "32 MiB written at a 4 MiB cap: transient heap {transient} B, peak {} B",
        info.bytes_max
    );
    assert!(
        transient < CAP4,
        "transient heap {transient} B through the commit"
    );
    assert_eq!(e.core().large_commits.load(Ordering::Relaxed), 1);
    assert_eq!(spill_files(d.path()), 0, "spill files after the commit");
    let check = |e: &Engine, what: &str| {
        let got = labelled(e, l);
        assert_eq!(got.len() as u64, N, "{what}");
        for (i, id) in ids.iter().enumerate().step_by(97) {
            assert_eq!(got[id], vec![(p, big(i as u64))], "{what}: node {id}");
        }
        assert_whole(e, what);
    };
    check(&e, "after the commit");
    drop(e);
    let e = reopen(d.path());
    check(&e, "after a reopen");
}

/// rmp #87 AC 2: with 1 to 8 runs, a transaction's point reads, scans and
/// index scans return its own writes merged with the committed state:
/// creations, overwrites, label changes and deletes whose newest value
/// lies in any run or in memory. One transaction is checked each time its
/// write set gains a run.
#[test]
fn reads_own_writes_merge_one_to_eight_runs() {
    let seed = crate::test_support::seed();
    let mut rng = StdRng::seed_from_u64(seed);
    let (_d, e) = db();
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    // Committed nodes, half of them with the label.
    let mut committed = Vec::new();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        for i in 0..64i64 {
            let labels: &[u64] = if i % 2 == 0 { &[l] } else { &[] };
            committed.push(tx.create_node(&g, labels, &[(p, Value::Int(i))]).unwrap());
        }
        tx.commit().unwrap();
    }
    with_quota(256 << 10, || {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        // The model: node -> Some((labelled, value)), or None once deleted.
        let mut model: BTreeMap<u64, Option<(bool, i64)>> = committed
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, Some((i % 2 == 0, i as i64))))
            .collect();
        let mut live: Vec<u64> = committed.clone();
        let mut step = 0i64;
        for runs in 1..=8usize {
            while tx.writes.runs() < runs {
                step += 1;
                let pick = |rng: &mut StdRng, live: &[u64]| live[rng.random_range(0..live.len())];
                match rng.random_range(0..8) {
                    0..=3 => {
                        let id = tx
                            .create_node(&g, &[l], &[(p, Value::Int(1000 + step))])
                            .unwrap();
                        model.insert(id, Some((true, 1000 + step)));
                        live.push(id);
                    }
                    4 | 5 => {
                        let id = pick(&mut rng, &live);
                        tx.set_property(&g, id, p, Value::Int(-step)).unwrap();
                        model.get_mut(&id).unwrap().as_mut().unwrap().1 = -step;
                    }
                    6 => {
                        let id = pick(&mut rng, &live);
                        let (has, _) = model[&id].unwrap();
                        if has {
                            tx.remove_label(&g, id, l).unwrap();
                        } else {
                            tx.add_label(&g, id, l).unwrap();
                        }
                        model.get_mut(&id).unwrap().as_mut().unwrap().0 = !has;
                    }
                    _ => {
                        let i = rng.random_range(0..live.len());
                        let id = live.swap_remove(i);
                        assert!(tx.delete_node(&g, id, true).unwrap());
                        model.insert(id, None);
                    }
                }
            }
            assert_eq!(tx.writes.runs(), runs);
            // Point reads.
            for (&id, want) in &model {
                let got = tx.node(&g, id).unwrap();
                match want {
                    None => assert_eq!(got, None, "{runs} runs: deleted node {id}"),
                    Some((has, v)) => {
                        let (labels, props) = got.unwrap_or_else(|| panic!("node {id}"));
                        assert_eq!(labels.contains(&l), *has, "{runs} runs: labels of {id}");
                        assert_eq!(props, vec![(p, Value::Int(*v))], "{runs} runs: node {id}");
                    }
                }
            }
            // A scan of the node tree.
            let mut scanned = Vec::new();
            tx.scan_prefix(g.nodes, b"", |k, _| {
                scanned.push(u64::from_be_bytes(k.try_into().unwrap()));
                true
            })
            .unwrap();
            let want: Vec<u64> = model
                .iter()
                .filter(|x| x.1.is_some())
                .map(|x| *x.0)
                .collect();
            assert_eq!(scanned, want, "{runs} runs: scan");
            // An index scan of the node lookup index over the label.
            let (lo, hi) = (l.to_be_bytes(), (l + 1).to_be_bytes());
            let got = tx
                .index_scan(&g, DEFAULT_LOOKUP_IDS[0], &lo, Some(&hi))
                .unwrap();
            let want: Vec<u64> = model
                .iter()
                .filter(|x| x.1.is_some_and(|(has, _)| has))
                .map(|x| *x.0)
                .collect();
            assert_eq!(got, want, "{runs} runs: index scan");
            println!(
                "{runs} runs: {} nodes checked after {step} writes",
                model.len()
            );
        }
        tx.abort();
    });
}

/// rmp #87 AC 3: an abort removes every spill file of the write set, and a
/// commit removes those of the write set and of its derivation.
#[test]
fn abort_removes_every_spill_file() {
    let (d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    for commit in [false, true] {
        with_quota(100_000, || {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            for _ in 0..400 {
                tx.create_node(&g, &[l], &[]).unwrap();
            }
            let files = tx.writes.file_paths();
            assert!(!files.is_empty(), "the write set spilled");
            assert!(files.iter().all(|f| f.exists()));
            if commit {
                tx.commit().unwrap();
            } else {
                tx.abort();
            }
            assert!(
                files.iter().all(|f| !f.exists()),
                "commit {commit}: {files:?}"
            );
            assert_eq!(spill_files(d.path()), 0, "commit {commit}");
        });
    }
}

/// The base state of the crash tests: 40 `Old` nodes, committed; returns
/// the two labels and the nodes.
fn crash_base(e: &Engine) -> (u64, u64, Vec<u64>) {
    let l = e.token(TokenKind::Label, "Old").unwrap();
    let m = e.token(TokenKind::Label, "New").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    let old = (0..40)
        .map(|_| tx.create_node(&g, &[l], &[]).unwrap())
        .collect();
    tx.commit().unwrap();
    (l, m, old)
}

/// The spilled transaction of the crash tests: relabels every `Old` node
/// `New`, and creates 150 `New` nodes with a 300-byte property; returns
/// the result of its statements and commit, which an injected crash may
/// fail.
fn crash_tx(e: &Engine, l: u64, m: u64, old: &[u64]) -> Result<Option<u64>> {
    with_quota(100_000, || {
        let mut tx = e.begin(Isolation::Serializable)?;
        let g = tx.graph(DEFAULT_GRAPH_ID)?;
        for &id in old {
            tx.remove_label(&g, id, l)?;
            tx.add_label(&g, id, m)?;
        }
        for i in 0..150u64 {
            tx.create_node(&g, &[m], &[(1, Value::String(format!("{i:0300}").into()))])?;
        }
        assert!(tx.writes.spilled());
        tx.commit()
    })
}

/// All or nothing: either 40 `Old` nodes and no `New` one, or 190 `New`
/// nodes and no `Old` one. Returns whether the commit is there.
fn all_or_nothing(e: &Engine, l: u64, m: u64, what: &str) -> bool {
    let (old, new) = (labelled(e, l).len(), labelled(e, m).len());
    assert!(
        (old, new) == (40, 0) || (old, new) == (0, 190),
        "{what}: {old} Old and {new} New nodes"
    );
    assert_whole(e, what);
    new == 190
}

/// rmp #87 AC 4: crashes before the large commit's sync, after it, after
/// a random internal batch of its apply and before `L_DONE`, each followed
/// by the loss, the partial keep or the tearing of the unsynced writes
/// ([`FaultStorage::crash`]), and crashes after a random number of storage
/// calls of the commit, give all-or-nothing results after reopen; a commit
/// that returned `Ok` is there; a crash after the sync is always there. The
/// re-apply is idempotent: stopped after some batches, or whole but before
/// its `L_DONE`, the next open applies it again to the same state. Runs on
/// persistent storage (real `fsync`) when `LPG_LAB_EXT4` is set.
#[test]
fn large_commit_crashes_give_all_or_nothing_and_the_reapply_is_idempotent() {
    let seed = crate::test_support::seed();
    let lab = std::env::var_os("LPG_LAB_EXT4").is_some();
    for root in crate::test_support::test_dirs() {
        let mut rng = StdRng::seed_from_u64(seed);
        let tmpfs = root.path().starts_with(crate::test_support::GRAPH_DIR);
        let fresh = || {
            let d = tempfile::tempdir_in(root.path()).unwrap();
            let f = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
            if tmpfs {
                f.skip_device_sync();
            }
            let e = Engine::create_tuned(
                d.path(),
                f.clone(),
                CAP,
                crate::test_support::OWNER,
                Arc::new(RecordingSink::default()),
                tuning(),
            )
            .unwrap();
            pause_gc(&e);
            let (l, m, old) = crash_base(&e);
            (d, f, e, l, m, old)
        };
        let open = |d: &Path, f: &Arc<FaultStorage>| {
            Engine::open_tuned(
                d,
                f.clone(),
                CAP,
                Arc::new(RecordingSink::default()),
                tuning(),
            )
        };
        // A dry run counts the commit's storage calls and internal batches.
        let (calls, batches) = {
            let (_d, f, e, l, m, old) = fresh();
            let before = f.points();
            *e.core().large_crash.lock().unwrap() = Some(LargeCrash::Apply(u64::MAX));
            crash_tx(&e, l, m, &old).unwrap();
            let calls = f.points() - before;
            let mut b = 0;
            for k in 1.. {
                let (_d, _f, e, l, m, old) = fresh();
                *e.core().large_crash.lock().unwrap() = Some(LargeCrash::Apply(k));
                if crash_tx(&e, l, m, &old).is_ok() {
                    b = k - 1;
                    break;
                }
                if k > 64 {
                    break;
                }
            }
            (calls, b)
        };
        assert!(batches >= 3, "precondition: {batches} internal batches");
        let modes = |rng: &mut StdRng| match rng.random_range(0..3) {
            0 => Crash::DropAll,
            1 => Crash::KeepRandom { seed: rng.random() },
            _ => Crash::Tear { seed: rng.random() },
        };
        let mut points = vec![
            LargeCrash::BeforeSync,
            LargeCrash::AfterSync,
            LargeCrash::Apply(1),
            LargeCrash::Apply(batches),
            LargeCrash::BeforeDone,
        ];
        for _ in 0..if lab { 6 } else { 2 } {
            points.push(LargeCrash::Apply(rng.random_range(1..=batches)));
        }
        let mut there = 0;
        for at in points {
            let (d, f, e, l, m, old) = fresh();
            *e.core().large_crash.lock().unwrap() = Some(at);
            assert!(crash_tx(&e, l, m, &old).is_err(), "{at:?}");
            drop(e);
            let mode = modes(&mut rng);
            f.crash(mode).unwrap();
            let e = open(d.path(), &f).unwrap();
            let got = all_or_nothing(&e, l, m, &format!("{at:?}, {mode:?}"));
            if at != LargeCrash::BeforeSync {
                assert!(got, "{at:?}: committed after the sync");
            }
            there += usize::from(got);
        }
        // Crashes after a random number of the commit's storage calls.
        for i in 0..if lab { 24 } else { 8 } {
            let (d, f, e, l, m, old) = fresh();
            let k = rng.random_range(0..calls);
            f.crash_after(k);
            let ok = crash_tx(&e, l, m, &old).is_ok();
            drop(e);
            let mode = modes(&mut rng);
            f.crash(mode).unwrap();
            let e = open(d.path(), &f).unwrap();
            let got = all_or_nothing(&e, l, m, &format!("call {k} of {calls}, {mode:?}"));
            assert!(!ok || got, "iteration {i}: an Ok commit is lost");
        }
        // The re-apply, stopped after some batches or before its `L_DONE`,
        // then run again.
        for stop in [2, u64::MAX] {
            let (d, f, e, l, m, old) = fresh();
            *e.core().large_crash.lock().unwrap() = Some(LargeCrash::AfterSync);
            assert!(crash_tx(&e, l, m, &old).is_err());
            drop(e);
            f.crash(Crash::DropAll).unwrap();
            REAPPLY_CRASH.with(|c| c.set(Some(stop)));
            let r = open(d.path(), &f);
            REAPPLY_CRASH.with(|c| c.set(None));
            assert!(r.is_err(), "stop {stop}: the re-apply was stopped");
            f.crash(Crash::DropAll).unwrap();
            let e = open(d.path(), &f).unwrap();
            assert!(all_or_nothing(
                &e,
                l,
                m,
                &format!("re-apply stopped at {stop}")
            ));
            drop(e);
            // A third open finds `L_DONE` and changes nothing.
            let e = open(d.path(), &f).unwrap();
            assert!(all_or_nothing(&e, l, m, "after L_DONE"));
        }
        println!(
            "{}: {calls} storage calls, {batches} batches, {there} named crashes kept the commit",
            root.path().display()
        );
    }
}

/// rmp #87 AC 5: a transaction whose write set spilled holds the graph X
/// lock; a writer of the same graph waits until it commits; a reader does
/// not wait.
#[test]
fn a_spilled_transaction_escalates_and_writers_wait_but_readers_do_not() {
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    let seen = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let n = tx.create_node(&g, &[l], &[]).unwrap();
        tx.commit().unwrap();
        n
    };
    let tx = with_quota(100_000, || {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        for _ in 0..400 {
            tx.create_node(&g, &[l], &[]).unwrap();
        }
        assert!(tx.writes.spilled());
        tx
    });
    assert_eq!(e.core().escalations.load(Ordering::Relaxed), 1);
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut w = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut w);
            w.create_node(&g, &[l], &[]).unwrap();
            w.commit().unwrap()
        });
        until_waiting(&e, 1);
        // A reader never waits.
        let mut r = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut r);
        assert!(r.node(&g, seen).unwrap().is_some());
        r.commit().unwrap();
        assert!(!writer.is_finished(), "the writer waits for the graph lock");
        tx.commit().unwrap();
        writer.join().unwrap();
    });
    assert_eq!(labelled(&e, l).len(), 402);
    assert_whole(&e, "after both commits");
}

/// rmp #87 AC 6: ordinary commits take the small path; a commit whose batch
/// exceeds one eighth of the pool's frames takes the large path without a
/// spill.
#[test]
fn ordinary_commits_take_the_small_path() {
    let (_d, e) = db();
    let l = e.token(TokenKind::Label, "L").unwrap();
    for _ in 0..5 {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        for _ in 0..10 {
            tx.create_node(&g, &[l], &[]).unwrap();
        }
        tx.commit().unwrap();
    }
    assert_eq!(e.core().large_commits.load(Ordering::Relaxed), 0);
    let frames = CAP / crate::storage::page::PAGE_SIZE as u64;
    with_quota(u64::MAX, || {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        for _ in 0..frames / 8 {
            tx.create_node(&g, &[l], &[]).unwrap();
        }
        assert!(!tx.writes.spilled());
        tx.commit().unwrap();
    });
    assert_eq!(e.core().large_commits.load(Ordering::Relaxed), 1);
    assert_eq!(labelled(&e, l).len() as u64, 50 + frames / 8);
    assert_whole(&e, "after the large batch");
}

/// A write of the L1 property test: tree, value (`None`: delete), stamp.
type BatchOp = (Tree, Option<Vec<u8>>, u64);

/// rmp #87 AC 8: the L1 bound ([`Store::logical_bound`]) holds the pages
/// any internal batch of a large commit or of its re-apply takes, over
/// random trees and batches: stamped and unstamped puts and deletes,
/// new and existing keys, keys up to 1 000 bytes (stamped trees) and values from empty to
/// several overflow pages. The free list is empty, so every page taken
/// extends the data file's page count.
#[test]
fn the_l1_bound_holds_the_pages_of_any_internal_batch() {
    let seed = crate::test_support::seed();
    let mut rng = StdRng::seed_from_u64(seed);
    let (mut worst, mut cases) = (0f64, 0);
    for case in 0..48 {
        let (_d, e) = db();
        pause_gc(&e);
        let trees = e.create_trees(2).unwrap();
        let key = |rng: &mut StdRng| -> Vec<u8> {
            let len = match rng.random_range(0..4) {
                0 => MAX_STAMPED_KEY,
                1 => rng.random_range(8..200),
                _ => 8,
            };
            (0..len).map(|_| rng.random_range(0..4u8)).collect()
        };
        let value = |rng: &mut StdRng| -> Vec<u8> {
            let len = match rng.random_range(0..6) {
                0 => rng.random_range(0..40_000),
                1 => rng.random_range(0..3000),
                _ => rng.random_range(0..100),
            };
            vec![rng.random::<u8>(); len]
        };
        // A random committed base.
        let mut existing: Vec<(Tree, Vec<u8>)> = Vec::new();
        for _ in 0..rng.random_range(0..4) {
            let kvs: Vec<(Tree, Vec<u8>, Vec<u8>)> = (0..rng.random_range(1..60))
                .map(|_| {
                    (
                        trees[rng.random_range(0..2)],
                        key(&mut rng),
                        value(&mut rng),
                    )
                })
                .collect();
            let batch: Vec<Write<'_>> = kvs
                .iter()
                .map(|(t, k, v)| Write {
                    tree: *t,
                    key: k,
                    value: Some(v),
                    stamp: 1,
                })
                .collect();
            e.commit(&batch, Default::default()).unwrap();
            existing.extend(kvs.into_iter().map(|(t, k, _)| (t, k)));
        }
        existing.sort_by(|a, b| (a.0.id(), &a.1).cmp(&(b.0.id(), &b.1)));
        existing.dedup_by(|a, b| a.0.id() == b.0.id() && a.1 == b.1);
        let store = e.store();
        let mut st = store.lock();
        let ts = st.log_ref().counters.commit_ts + 1;
        let n = rng.random_range(1..=48);
        let mut ops: BTreeMap<(u64, Vec<u8>), BatchOp> = BTreeMap::new();
        for _ in 0..n {
            let (t, k) = if !existing.is_empty() && rng.random_bool(0.5) {
                existing[rng.random_range(0..existing.len())].clone()
            } else {
                (trees[rng.random_range(0..2)], key(&mut rng))
            };
            let stamp = if rng.random_bool(0.7) { ts } else { 0 };
            let v = rng.random_bool(0.75).then(|| value(&mut rng));
            ops.insert((t.id(), k), (t, v, stamp));
        }
        let writes: Vec<Write<'_>> = ops
            .iter()
            .map(|((_, k), (t, v, s))| Write {
                tree: *t,
                key: k,
                value: v.as_deref(),
                stamp: *s,
            })
            .collect();
        let bound = store.logical_bound(&writes, 0).unwrap();
        let before = e.core().data.page_count();
        store
            .apply_logical(&mut st, None, &[], &writes, ts)
            .unwrap();
        let taken = e.core().data.page_count() - before;
        assert!(
            taken <= bound,
            "seed {seed} case {case}: {taken} pages taken, bound {bound}, {n} writes"
        );
        if bound > 0 {
            worst = worst.max(taken as f64 / bound as f64);
        }
        cases += 1;
        drop(st);
    }
    println!("{cases} cases: largest pages taken / bound = {worst:.3}");
}

/// rmp #87 AC 10 (from #81): deleting a node of degree 10⁵ succeeds under a
/// 4 MiB cap, smaller than its adjacency (2 × 10⁵ entries, more than 8 MiB
/// of keys): the write set spills and the commit takes the large path.
#[test]
fn deleting_a_node_of_degree_ten_to_the_fifth_succeeds_under_a_small_cap() {
    use crate::storage::btree::Keys;
    use crate::storage::graph::{Adj, IN, OUT, adj_key, encode_edge};
    use crate::test_support::{Generated, install_generated};
    const MANY: u64 = 100_000;
    const CAP4: u64 = 4 << 20;
    let (d, e) = db_with_cap(CAP4);
    pause_gc(&e);
    crate::test_support::drop_default_lookups(&e);
    let t = e.token(TokenKind::EdgeType, "T").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    let hub = tx.create_node(&g, &[], &[]).unwrap();
    tx.commit().unwrap();
    let first = 1_000_000u64;
    let mut edges = Generated::new(MANY, |i, k, v| {
        k.extend_from_slice(&element_key(first + i));
        v.extend_from_slice(&encode_edge(hub, hub, t, &[]).unwrap());
    });
    let mut adj = Generated::new(2 * MANY, |j, k, _| {
        let (dir, i) = if j < MANY { (OUT, j) } else { (IN, j - MANY) };
        k.extend_from_slice(&adj_key(Adj {
            node: hub,
            dir,
            ty: t,
            nbr: hub,
            edge: first + i,
        }));
    });
    install_generated(
        &e,
        vec![
            (g.edges, Keys::Prefix, &mut edges),
            (g.adj, Keys::Fields, &mut adj),
        ],
    );
    let adjacency_bytes = 2 * MANY * crate::storage::btree::node::ADJ_KEY_LEN as u64;
    assert!(
        CAP4 < adjacency_bytes,
        "precondition: the cap is below the adjacency"
    );
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert!(tx.delete_node(&g, hub, true).unwrap());
    assert!(tx.writes.spilled());
    tx.commit().unwrap();
    assert_eq!(e.core().large_commits.load(Ordering::Relaxed), 1);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    assert!(tx.node(&g, hub).unwrap().is_none());
    let mut left = 0;
    tx.scan_prefix(g.adj, b"", |_, _| {
        left += 1;
        true
    })
    .unwrap();
    assert_eq!(left, 0, "adjacency entries left");
    tx.commit().unwrap();
    assert_whole(&e, "after the delete");
    drop(e);
    let e = reopen(d.path());
    assert_whole(&e, "reopened");
}

/// The heap of a transaction's writes allowed beyond the most it is
/// charged (rmp #130 AC 3): the per-write buffers (the map key and the
/// tagged value) and the B+tree reads of each write. Measured on 1 to 8
/// runs: the peak heap stayed 13 485 B **below** the charge.
const WS_HEAP_SLACK: u64 = 16 << 10;

/// rmp #130 AC 3: over write sets of 1 to 8 runs, the peak heap of a
/// transaction's writes (allocation counter) stays within the most it is
/// charged plus [`WS_HEAP_SLACK`]: the write set's entries, filters and
/// block indexes, the key locks and the write keys are charged at least
/// what they allocate, the lock table's resizes included. A snapshot
/// transaction keeps no read set. The quota, 256 KiB, makes each run take
/// a few hundred to a few thousand writes.
#[test]
fn the_write_set_heap_stays_within_its_charge_over_1_to_8_runs() {
    const Q: u64 = 256 << 10;
    let (_d, e) = db_with_cap(64 << 20);
    pause_gc(&e);
    let l = e.token(TokenKind::Label, "H").unwrap();
    // The pages the writes read are loaded once, outside the measure.
    with_quota(Q, || {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = graph(&mut tx);
        while tx.writes.runs() < 2 {
            tx.create_node(&g, &[l], &[]).unwrap();
        }
        tx.abort();
    });
    for runs in 1..=8usize {
        with_quota(Q, || {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let g = graph(&mut tx);
            let mut charged = tx.memory_held();
            let mut writes = 0u64;
            let info = allocation_counter::measure(|| {
                while tx.writes.runs() < runs {
                    tx.create_node(&g, &[l], &[]).unwrap();
                    writes += 1;
                    charged = charged.max(tx.memory_held());
                }
            });
            println!(
                "{runs} runs, {writes} writes: peak heap {} B, most charged {charged} B",
                info.bytes_max
            );
            assert!(
                info.bytes_max <= charged + WS_HEAP_SLACK,
                "{runs} runs: peak heap {} B, most charged {charged} B",
                info.bytes_max
            );
            tx.abort();
        });
    }
}

/// rmp #130: the copy bound ([`Store::copy_bound`]) holds the page copies
/// any internal batch of a large commit takes, over random trees and
/// batches under the large commit's condition: a stamped tree with keys up
/// to 1 000 bytes and values from empty to several overflow pages, puts
/// and deletes, new and existing keys; an unstamped tree with inline
/// values. Each single write's bound is at most [`copy_cap`] at
/// [`height_cap`] of the data file, the per-batch reserve of the apply.
#[test]
fn the_copy_bound_holds_the_page_copies_of_any_internal_batch() {
    use crate::storage::btree::{copy_cap, height_cap};
    let seed = crate::test_support::seed();
    let mut rng = StdRng::seed_from_u64(seed ^ 0x130);
    let (mut worst, mut most, mut cases) = (0f64, 0u64, 0);
    for case in 0..48 {
        let (_d, e) = db();
        pause_gc(&e);
        let trees = e.create_trees(2).unwrap();
        let stamped = trees[0];
        let key = |rng: &mut StdRng| -> Vec<u8> {
            let len = match rng.random_range(0..4) {
                0 => MAX_STAMPED_KEY,
                1 => rng.random_range(8..200),
                _ => 8,
            };
            (0..len).map(|_| rng.random_range(0..4u8)).collect()
        };
        let value = |rng: &mut StdRng, t: Tree| -> Vec<u8> {
            let len = match (t == stamped, rng.random_range(0..6)) {
                (true, 0) => rng.random_range(0..40_000),
                (true, 1) => rng.random_range(0..3000),
                _ => rng.random_range(0..100),
            };
            vec![rng.random::<u8>(); len]
        };
        // A random committed base: stamped entries in the stamped tree,
        // inline unstamped ones in the other.
        let mut existing: Vec<(Tree, Vec<u8>)> = Vec::new();
        for _ in 0..rng.random_range(0..5) {
            let kvs: Vec<(Tree, Vec<u8>, Vec<u8>)> = (0..rng.random_range(1..80))
                .map(|_| {
                    let t = trees[rng.random_range(0..2)];
                    (t, key(&mut rng), value(&mut rng, t))
                })
                .collect();
            let batch: Vec<Write<'_>> = kvs
                .iter()
                .map(|(t, k, v)| Write {
                    tree: *t,
                    key: k,
                    value: Some(v),
                    stamp: u64::from(*t == stamped),
                })
                .collect();
            e.commit(&batch, Default::default()).unwrap();
            existing.extend(kvs.into_iter().map(|(t, k, _)| (t, k)));
        }
        existing.sort_by(|a, b| (a.0.id(), &a.1).cmp(&(b.0.id(), &b.1)));
        existing.dedup_by(|a, b| a.0.id() == b.0.id() && a.1 == b.1);
        let store = e.store();
        let mut st = store.lock();
        let ts = st.log_ref().counters.commit_ts + 1;
        let n = rng.random_range(1..=48);
        let mut ops: BTreeMap<(u64, Vec<u8>), BatchOp> = BTreeMap::new();
        for _ in 0..n {
            let (t, k) = if !existing.is_empty() && rng.random_bool(0.5) {
                existing[rng.random_range(0..existing.len())].clone()
            } else {
                (trees[rng.random_range(0..2)], key(&mut rng))
            };
            let stamp = if t == stamped { ts } else { 0 };
            let v = rng.random_bool(0.75).then(|| value(&mut rng, t));
            ops.insert((t.id(), k), (t, v, stamp));
        }
        let writes: Vec<Write<'_>> = ops
            .iter()
            .map(|((_, k), (t, v, s))| Write {
                tree: *t,
                key: k,
                value: v.as_deref(),
                stamp: *s,
            })
            .collect();
        let bound = store.copy_bound(&writes, 0).unwrap();
        let height = height_cap(e.core().data.page_count());
        for w in &writes {
            let one = store.copy_bound(std::slice::from_ref(w), 0).unwrap();
            let longest = w.value.map_or(0, <[u8]>::len);
            assert!(
                one <= copy_cap(height, 0, longest),
                "seed {seed} case {case}: one write's bound {one} above the cap"
            );
        }
        let calls = &e.core().pool.copy_calls;
        let before = calls.load(Ordering::SeqCst);
        store
            .apply_logical(&mut st, None, &[], &writes, ts)
            .unwrap();
        let copies = calls.load(Ordering::SeqCst) - before;
        assert!(
            copies <= bound,
            "seed {seed} case {case}: {copies} page copies, bound {bound}, {n} writes"
        );
        worst = worst.max(copies as f64 / bound as f64);
        most = most.max(copies);
        cases += 1;
        drop(st);
    }
    println!("{cases} cases: most page copies {most}, largest copies / bound = {worst:.3}");
}

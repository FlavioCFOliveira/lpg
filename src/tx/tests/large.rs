//! The private write-set spill and the large-commit path (TS-14 Private
//! write sets, TS-15 Escalation, TS-16 Large path, design D2, rmp #87).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::*;
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_LOOKUP_IDS, TokenKind};
use crate::storage::btree::{MAX_STAMPED_KEY, Write};
use crate::storage::fault::{Crash, FaultStorage};
use crate::storage::graph::{Graph, element_key, recount};
use crate::test_support::lpg_test;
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

pub(super) fn graph(tx: &mut Transaction) -> Graph {
    tx.graph(DEFAULT_GRAPH_ID).unwrap()
}

pub(super) fn assert_whole(e: &Engine, what: &str) {
    let mut p = e.check_integrity().unwrap();
    // These tests number property keys without naming them, and one gives
    // its generated edges their identifiers itself.
    p.retain(|m| !m.contains("has PropertyKey") && !m.contains("the next identifier"));
    assert!(p.is_empty(), "{what}: {p:?}");
    assert_eq!(
        e.core().catalog.stats().exact(),
        recount(e.core(), &e.store()).unwrap(),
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
pub(super) fn labelled(e: &Engine, label: u64) -> BTreeMap<u64, Vec<(u64, Value)>> {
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

lpg_test! {
    /// rmp #87 AC 2: with 1 to 8 runs, a transaction's point reads, scans and
    /// index scans return its own writes merged with the committed state:
    /// creations, overwrites, label changes and deletes whose newest value
    /// lies in any run or in memory. One transaction is checked each time its
    /// write set gains a run.
    fn reads_own_writes_merge_one_to_eight_runs(ctx) {
        let mut rng = ctx.stream("workload");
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
                    let pick = |rng: &mut ChaCha8Rng, live: &[u64]| live[rng.random_range(0..live.len())];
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
pub(super) fn crash_base(e: &Engine) -> (u64, u64, Vec<u64>) {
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
    crash_tx_from(e, l, m, old, || ())
}

/// [`crash_tx`] that runs `before` just before the commit.
pub(super) fn crash_tx_from(
    e: &Engine,
    l: u64,
    m: u64,
    old: &[u64],
    before: impl FnOnce(),
) -> Result<Option<u64>> {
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
        before();
        tx.commit()
    })
}

/// All or nothing: either 40 `Old` nodes and no `New` one, or 190 `New`
/// nodes and no `Old` one. Returns whether the commit is there.
pub(super) fn all_or_nothing(e: &Engine, l: u64, m: u64, what: &str) -> bool {
    let (old, new) = (labelled(e, l).len(), labelled(e, m).len());
    assert!(
        (old, new) == (40, 0) || (old, new) == (0, 190),
        "{what}: {old} Old and {new} New nodes"
    );
    assert_whole(e, what);
    new == 190
}

lpg_test! {
    /// rmp #87 AC 4: crashes before the large commit's sync, after it, after
    /// a random internal batch of its apply and before `L_DONE`, each followed
    /// by the loss, the partial keep or the tearing of the unsynced writes
    /// ([`FaultStorage::crash`]), and crashes after a random number of storage
    /// calls of the commit, give all-or-nothing results after reopen; a commit
    /// that returned `Ok` is there; a crash after the sync is always there. The
    /// re-apply is idempotent: stopped after some batches, or whole but before
    /// its `L_DONE`, the next open applies it again to the same state. Runs on
    /// persistent storage (real `fsync`) when `LPG_LAB_EXT4` is set.
    fn large_commit_crashes_give_all_or_nothing_and_the_reapply_is_idempotent(ctx) {
        let lab = std::env::var_os("LPG_LAB_EXT4").is_some();
        for root in crate::test_support::test_dirs() {
            // The same stream in each directory, as one seed was before.
            let mut rng = ctx.stream("workload");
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
                // The dry run's internal batches (rmp #135: batches are halved
                // to the reserve, so there can be many); a crash after the
                // last one fails the commit, one more is never reached.
                let b = e.core().large_batches.load(Ordering::Relaxed);
                for (k, fails) in [(b, true), (b + 1, false)] {
                    let (_d, _f, e, l, m, old) = fresh();
                    *e.core().large_crash.lock().unwrap() = Some(LargeCrash::Apply(k));
                    assert_eq!(
                        crash_tx(&e, l, m, &old).is_err(),
                        fails,
                        "Apply({k}) of {b}"
                    );
                }
                (calls, b)
            };
            assert!(batches >= 3, "precondition: {batches} internal batches");
            println!("{batches} internal batches, {calls} storage calls");
            let modes = |rng: &mut ChaCha8Rng| match rng.random_range(0..3) {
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
                let r = crash_tx(&e, l, m, &old);
                // Before the group is written, the failure is final.
                let unknown = matches!(r, Err(Error::CommitUnknown(_)));
                assert!(r.is_err() && unknown == (at != LargeCrash::BeforeSync), "{at:?}: {r:?}");
                drop(e);
                let mode = modes(&mut rng);
                f.crash(mode).unwrap();
                let e = open(d.path(), &f).unwrap();
                let got = all_or_nothing(&e, l, m, &format!("{at:?}, {mode:?}"));
                assert_eq!(got, unknown, "{at:?}: committed by the sync");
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
}

lpg_test! {
    /// rmp #378: a crash at every storage call of an open that applies a
    /// large commit again. The state before it is the one a crash after the
    /// commit's sync leaves. Each crash drops every unsynced write (a power
    /// loss) or keeps all of them (a killed process); the next open holds the
    /// whole commit and passes the integrity check. Before the fix, the groups of the
    /// re-apply were sealed before the open had a salt: a crash among them
    /// left pages whose log records the next open refused.
    fn every_crash_point_of_an_open_that_reapplies_a_large_commit_recovers(ctx) {
        let _ = ctx;
        for root in crate::test_support::test_dirs() {
            let tmpfs = root.path().starts_with(crate::test_support::GRAPH_DIR);
            let fault = || {
                let f = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
                if tmpfs {
                    f.skip_device_sync();
                }
                f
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
            // The state whose open applies the commit again.
            let base = tempfile::tempdir_in(root.path()).unwrap();
            let f = fault();
            let e = Engine::create_tuned(
                base.path(),
                f.clone(),
                CAP,
                crate::test_support::OWNER,
                Arc::new(RecordingSink::default()),
                tuning(),
            )
            .unwrap();
            pause_gc(&e);
            let (l, m, old) = crash_base(&e);
            *e.core().large_crash.lock().unwrap() = Some(LargeCrash::AfterSync);
            assert!(crash_tx(&e, l, m, &old).is_err());
            drop(e);
            f.crash(Crash::DropAll).unwrap();
            let copy = || {
                let d = tempfile::tempdir_in(root.path()).unwrap();
                crate::test_support::copy_dir(base.path(), d.path());
                d
            };
            let points = {
                let (d, f) = (copy(), fault());
                let e = open(d.path(), &f).unwrap();
                assert!(
                    e.core().large_batches.load(Ordering::Relaxed) > 0,
                    "precondition: the open applies the commit again"
                );
                let n = f.points();
                assert!(all_or_nothing(&e, l, m, "no crash"));
                n
            };
            for mode in [Crash::DropAll, Crash::KeepAll] {
                for k in 0..points {
                    let what = format!("call {k} of {points}, {mode:?}");
                    let (d, f) = (copy(), fault());
                    f.crash_after(k);
                    let r = open(d.path(), &f);
                    assert!(r.is_err(), "{what}: the open passed its crash point");
                    drop(r);
                    f.crash(mode).unwrap();
                    let e = open(d.path(), &f).unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert!(all_or_nothing(&e, l, m, &what), "{what}: the commit is lost");
                }
            }
            println!("{}: {points} crash points, 2 modes", root.path().display());
        }
    }
}

/// rmp #378: opens killed at the end of their re-apply leave the commit's
/// stamps in place, so that the next one changes nothing: the garbage left
/// is that of one apply, one version for each value replaced. Before the
/// fix the re-apply froze the stamps it had just written, and the next one
/// put every value again over itself: over an overflow value, its version
/// entry existed already, and the database could not be opened.
#[test]
fn a_reapply_repeated_after_kills_changes_nothing() {
    const NODES: usize = 48;
    let long = |c: &str| Value::string(&c.repeat(30_000));
    let (d, e) = db();
    pause_gc(&e);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    let ids: Vec<u64> = (0..NODES)
        .map(|_| tx.create_node(&g, &[], &[(1, long("a"))]).unwrap())
        .collect();
    tx.commit().unwrap();
    *e.core().large_crash.lock().unwrap() = Some(LargeCrash::AfterSync);
    let r = with_quota(100_000, || {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for &id in &ids {
            tx.set_property(&g, id, 1, long("b")).unwrap();
        }
        tx.create_node(&g, &[], &[(1, long("b"))]).unwrap();
        tx.commit()
    });
    assert!(r.is_err());
    drop(e);
    let paused = || crate::tx::gc::PAUSED_AT_START.lock().unwrap();
    paused().push(d.path().to_path_buf());
    for i in 0..3 {
        REAPPLY_CRASH.with(|c| c.set(Some(u64::MAX)));
        let r = Engine::open_tuned(
            d.path(),
            no_flush(),
            CAP,
            Arc::new(RecordingSink::default()),
            tuning(),
        );
        REAPPLY_CRASH.with(|c| c.set(None));
        let r = r.map(drop).unwrap_err().to_string();
        assert!(r.contains("injected"), "open {i}: {r}");
    }
    let e = reopen(d.path());
    paused().retain(|p| p != d.path());
    assert_eq!(super::gc::garbage_entries(&e).len(), NODES);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = graph(&mut tx);
    let mut n = 0;
    tx.scan_prefix(g.nodes, b"", |_, v| {
        assert!(v.ends_with(b"bbbb"));
        n += 1;
        true
    })
    .unwrap();
    drop(tx);
    assert_eq!(n, NODES + 1);
    assert_whole(&e, "after three killed re-applies");
    crate::tx::gc::pass(e.core()).unwrap();
    assert!(super::gc::garbage_entries(&e).is_empty());
    assert_whole(&e, "after the pass");
}

/// rmp #378: no frame is sealed with salt 0, the salt of an open that has
/// none yet: neither the group of a small commit nor the groups a large
/// commit writes as it goes. The commit fails, the database is unusable
/// and the log holds no such frame.
#[test]
fn no_frame_is_sealed_without_a_salt() {
    use crate::storage::wal::{FRAME_BYTES, FRAME_SIZE, decode_frame, tests::durable_segments};
    for large in [false, true] {
        let (d, e) = db();
        pause_gc(&e);
        let (l, m, old) = crash_base(&e);
        let t = tree(&e);
        e.core().wal.set_salt(0);
        let r = if large {
            crash_tx(&e, l, m, &old)
        } else {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            tx.put(t, b"k", b"v").unwrap();
            tx.commit()
        };
        assert!(r.is_err(), "large {large}: {r:?}");
        assert!(e.check().is_err(), "large {large}");
        drop(e);
        for (first, bytes) in durable_segments(d.path(), 1) {
            for (i, f) in bytes.as_chunks::<FRAME_SIZE>().0.iter().enumerate() {
                if let Some(h) = decode_frame(f, first + i as u64 * FRAME_BYTES) {
                    assert_ne!(h.salt, 0, "large {large}: frame {i} of segment {first}");
                }
            }
        }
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

lpg_test! {
    /// rmp #87 AC 8: the L1 bound ([`Store::logical_bound`]) holds the pages
    /// any internal batch of a large commit or of its re-apply takes, over
    /// random trees and batches: stamped and unstamped puts and deletes,
    /// new and existing keys, keys up to 1 000 bytes (stamped trees) and values from empty to
    /// several overflow pages. The free list is empty, so every page taken
    /// extends the data file's page count.
    fn the_l1_bound_holds_the_pages_of_any_internal_batch(ctx) {
        let seed = ctx.seed_text();
        let mut rng = ctx.stream("workload");
        let (mut worst, mut cases) = (0f64, 0);
        for case in 0..48 {
            let (_d, e) = db();
            pause_gc(&e);
            let trees = e.create_trees(2).unwrap();
            let key = |rng: &mut ChaCha8Rng| -> Vec<u8> {
                let len = match rng.random_range(0..4) {
                    0 => MAX_STAMPED_KEY,
                    1 => rng.random_range(8..200),
                    _ => 8,
                };
                (0..len).map(|_| rng.random_range(0..4u8)).collect()
            };
            let value = |rng: &mut ChaCha8Rng| -> Vec<u8> {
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
}

/// rmp #87 AC 10 (from #81): deleting a node of degree 10⁵ succeeds under a
/// 4 MiB cap, smaller than its adjacency (2 × 10⁵ entries of 33 bytes,
/// 6.6 MB): the write set spills and the commit takes the large path. Its
/// apply's reserve (rmp #135: 78 copy pages and a 150-page frame credit)
/// fits because the commit gives its 2.2 MB read set back after
/// validating it.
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

lpg_test! {
    /// rmp #130: the copy bound ([`Store::copy_bound`]) holds the page copies
    /// any internal batch of a large commit takes, over random trees and
    /// batches under the large commit's condition: a stamped tree with keys up
    /// to 1 000 bytes and values from empty to several overflow pages, puts
    /// and deletes, new and existing keys; an unstamped tree with inline
    /// values. Each single write's bound is at most [`copy_cap`] at the
    /// greatest tree height now, the per-batch reserve of the apply (rmp #135).
    fn the_copy_bound_holds_the_page_copies_of_any_internal_batch(ctx) {
        use crate::storage::btree::copy_cap;
        let seed = ctx.seed_text();
        let mut rng = ctx.stream("copy-bound");
        let (mut worst, mut most, mut cases) = (0f64, 0u64, 0);
        for case in 0..48 {
            let (_d, e) = db();
            pause_gc(&e);
            let trees = e.create_trees(2).unwrap();
            let stamped = trees[0];
            let key = |rng: &mut ChaCha8Rng| -> Vec<u8> {
                let len = match rng.random_range(0..4) {
                    0 => MAX_STAMPED_KEY,
                    1 => rng.random_range(8..200),
                    _ => 8,
                };
                (0..len).map(|_| rng.random_range(0..4u8)).collect()
            };
            let value = |rng: &mut ChaCha8Rng, t: Tree| -> Vec<u8> {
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
            let garbage = store.trees.garbage().expect("a garbage tree");
            let height = [trees[0], trees[1], garbage]
                .iter()
                .map(|t| store.tree_height(*t).unwrap())
                .max()
                .unwrap();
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
}

/// The measured effects of one unlogged [`Store::apply_logical`] batch of
/// the bound tests (rmp #135).
struct Measured {
    /// Page copies.
    copies: u64,
    /// Pages taken: the data file's growth (the free list is empty or
    /// never reused in the batch).
    taken: u64,
    /// Per tree: leaf changes and removals of a child.
    per_tree: BTreeMap<u64, (u64, u64)>,
    /// Pages the batch freed and took again.
    reused: u64,
}

/// Applies `writes` as one unlogged batch at `ts` and measures it.
fn measure_batch(e: &Engine, writes: &[Write<'_>], ts: u64) -> Measured {
    use crate::storage::btree::measured;
    let store = e.store();
    let mut st = store.lock();
    let calls = &e.core().pool.copy_calls;
    let before = (calls.load(Ordering::SeqCst), e.core().data.page_count());
    measured::take();
    measured::take_reused();
    store.apply_logical(&mut st, None, &[], writes, ts).unwrap();
    Measured {
        copies: calls.load(Ordering::SeqCst) - before.0,
        taken: e.core().data.page_count() - before.1,
        per_tree: measured::take(),
        reused: measured::take_reused(),
    }
}

lpg_test! {
    /// rmp #135 AC 3/4: over random batches with puts, stamped deletes,
    /// unstamped deletes that empty leaves, and puts and deletes over
    /// delete-stamped entries (whose garbage entries the batch removes), every
    /// measured effect stays within its proven bound
    /// ([`Store::batch_bounds`]): leaf changes and removals per tree within
    /// [`LeafChanges`], each tree's height within its measured height plus
    /// [`root_splits_cap`], page copies within C, pages taken within B, both
    /// together within the frame bound F, and no page freed and taken again.
    /// Each single write's bounds are within [`copy_cap`] and [`frame_cap`]
    /// at the greatest height now.
    fn the_batch_bounds_hold_over_random_batches_with_deletes(ctx) {
        use crate::storage::btree::{copy_cap, frame_cap, root_splits_cap};
        let seed = ctx.seed_text();
        let mut rng = ctx.stream("batch-bounds");
        let (mut worst_c, mut worst_b, mut removals, mut garbage_changes) = (0f64, 0f64, 0, 0);
        let mut grew = 0;
        // At least 48 cases, then more until a batch removed a page and one
        // changed the garbage tree: whether a random case empties a whole
        // leaf depends on the seed, and both paths must be exercised. 480
        // cases without them is a failure.
        let mut cases = 0;
        for case in 0..480 {
            if case >= 48 && removals > 0 && garbage_changes > 0 {
                break;
            }
            cases += 1;
            let (_d, e) = db();
            pause_gc(&e);
            let trees = e.create_trees(2).unwrap();
            let (stamped, plain) = (trees[0], trees[1]);
            let long = rng.random_bool(0.3);
            let key = |rng: &mut ChaCha8Rng| -> Vec<u8> {
                let len = match rng.random_range(0..4) {
                    0 if long => MAX_STAMPED_KEY,
                    1 => rng.random_range(8..200),
                    _ => 8,
                };
                (0..len).map(|_| rng.random_range(0..4u8)).collect()
            };
            let value = |rng: &mut ChaCha8Rng, t: Tree| -> Vec<u8> {
                let len = match (t == stamped, rng.random_range(0..6)) {
                    (true, 0) => rng.random_range(0..40_000),
                    (true, 1) => rng.random_range(0..3000),
                    _ => rng.random_range(0..100),
                };
                vec![rng.random::<u8>(); len]
            };
            // A random committed base: stamped entries, some of them then
            // delete-stamped, and unstamped inline ones.
            let mut existing: Vec<(Tree, Vec<u8>)> = Vec::new();
            for _ in 0..rng.random_range(1..5) {
                let kvs: Vec<(Tree, Vec<u8>, Vec<u8>)> = (0..rng.random_range(1..200))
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
            let dead: Vec<Write<'_>> = existing
                .iter()
                .filter(|(t, _)| *t == stamped)
                .filter(|_| rng.random_bool(0.5))
                .map(|(t, k)| Write {
                    tree: *t,
                    key: k,
                    value: None,
                    stamp: 2,
                })
                .collect();
            if !dead.is_empty() {
                e.commit(&dead, Default::default()).unwrap();
            }
            let store = e.store();
            let ts = (store.lock().log_ref().counters.commit_ts + 1).max(3);
            // The batch: a run of unstamped deletes over consecutive keys, so
            // that leaves empty, then random writes.
            let mut ops: BTreeMap<(u64, Vec<u8>), BatchOp> = BTreeMap::new();
            let plain_keys: Vec<&(Tree, Vec<u8>)> =
                existing.iter().filter(|(t, _)| *t == plain).collect();
            if !plain_keys.is_empty() && rng.random_bool(0.5) {
                let from = rng.random_range(0..plain_keys.len());
                for (t, k) in plain_keys.iter().skip(from).take(rng.random_range(1..400)) {
                    ops.insert((t.id(), k.clone()), (*t, None, 0));
                }
            }
            let n = rng.random_range(1..=48);
            for _ in 0..n {
                let (t, k) = if !existing.is_empty() && rng.random_bool(0.6) {
                    existing[rng.random_range(0..existing.len())].clone()
                } else {
                    (trees[rng.random_range(0..2)], key(&mut rng))
                };
                let stamp = if t == stamped { ts } else { 0 };
                let v = rng.random_bool(0.7).then(|| value(&mut rng, t));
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
            let garbage = store.trees.garbage().expect("a garbage tree");
            let all = [stamped, plain, garbage];
            let heights: Vec<u64> = all.iter().map(|t| store.tree_height(*t).unwrap()).collect();
            let height = *heights.iter().max().unwrap();
            let b = store.batch_bounds(&writes, 0).unwrap();
            let counted = store.leaf_changes(&writes, 0);
            for w in &writes {
                let one = store.batch_bounds(std::slice::from_ref(w), 0).unwrap();
                let longest = w.value.map_or(0, <[u8]>::len);
                assert!(
                    one.copies <= copy_cap(height, 0, longest)
                        && one.frames <= frame_cap(height, 0, longest),
                    "seed {seed} case {case}: one write's bounds {one:?} above the caps"
                );
            }
            let m = measure_batch(&e, &writes, ts);
            let what = format!("seed {seed} case {case}, {} writes", writes.len());
            for (t, h) in all.iter().zip(&heights) {
                let (changes, removed) = m.per_tree.get(&t.id()).copied().unwrap_or_default();
                let (c, r) = counted.of(t.id());
                assert!(
                    changes <= c && removed <= r,
                    "{what}: tree {}: measured ({changes}, {removed}) above counted ({c}, {r})",
                    t.id()
                );
                let after = store.tree_height(*t).unwrap();
                assert!(
                    after <= h + root_splits_cap(*h, c),
                    "{what}: tree {} grew from {h} to {after} with {c} leaf changes",
                    t.id()
                );
                grew += u64::from(after > *h);
                removals += removed;
            }
            garbage_changes += m.per_tree.get(&garbage.id()).map_or(0, |x| x.0);
            assert_eq!(m.reused, 0, "{what}: a freed page was taken again");
            assert!(
                m.copies <= b.copies,
                "{what}: {} copies, bound {b:?}",
                m.copies
            );
            assert!(
                m.taken <= b.pages,
                "{what}: {} pages taken, bound {b:?}",
                m.taken
            );
            assert!(
                m.copies + m.taken <= b.frames,
                "{what}: {} pages held, bound {b:?}",
                m.copies + m.taken
            );
            worst_c = worst_c.max(m.copies as f64 / b.copies as f64);
            worst_b = worst_b.max(m.taken as f64 / b.pages.max(1) as f64);
        }
        println!(
            "{cases} cases: largest copies / C = {worst_c:.3}, pages / B = {worst_b:.3}; \
             {removals} removals, {garbage_changes} garbage leaf changes, {grew} trees grew"
        );
        assert!(
            removals > 0,
            "no batch of {cases} cases removed a page: the delete paths were not exercised"
        );
        assert!(
            garbage_changes > 0,
            "no batch of {cases} cases changed the garbage tree"
        );
    }
}

/// rmp #135 (FINDING 956, defect 1): a stamped put over a delete-stamped
/// entry makes two leaf changes in the garbage tree (the old delete
/// stamp's entry goes, the version entry's comes), and so does a stamped
/// delete over one; [`LeafChanges`] counts both, where the bounds of #87
/// and #130 counted one.
#[test]
fn stamped_writes_over_delete_stamped_entries_make_two_garbage_changes() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = e.create_trees(1).unwrap()[0];
    let keys: Vec<Vec<u8>> = (0..40u32).map(|i| i.to_be_bytes().to_vec()).collect();
    let put = |stamp, v: Option<&'static [u8]>| -> Vec<Write<'_>> {
        keys.iter()
            .map(|k| Write {
                tree: t,
                key: k,
                value: v,
                stamp,
            })
            .collect()
    };
    e.commit(&put(1, Some(b"v")), Default::default()).unwrap();
    e.commit(&put(2, None), Default::default()).unwrap();
    let store = e.store();
    let garbage = store.trees.garbage().unwrap();
    for (half, v) in [(0, Some(&b"w"[..])), (1, None)] {
        let ts = 10 + half;
        let writes: Vec<Write<'_>> = put(ts, v)
            .into_iter()
            .skip(half as usize * 20)
            .take(20)
            .collect();
        let counted = store.leaf_changes(&writes, 0).of(garbage.id());
        let m = measure_batch(&e, &writes, ts);
        let (changes, removed) = m.per_tree[&garbage.id()];
        assert_eq!(changes, 40, "{v:?}: 20 writes, two garbage changes each");
        assert_eq!(counted.0, 40, "{v:?}: counted");
        assert!(removed <= counted.1);
    }
}

/// rmp #135 (FINDING 956, defect 2): the internal `garbage_delete`s of
/// stamped deletes over delete-stamped entries empty garbage leaves and
/// free them; the page bound counts them as removing deletes, and the
/// pages taken and copies stay within the bounds.
#[test]
fn internal_garbage_deletes_stay_within_the_page_bound() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = e.create_trees(1).unwrap()[0];
    let keys: Vec<Vec<u8>> = (0..1500u32)
        .map(|i| {
            let mut k = vec![7u8; 200];
            k.extend_from_slice(&i.to_be_bytes());
            k
        })
        .collect();
    let all = |stamp, v: Option<&'static [u8]>| -> Vec<Write<'_>> {
        keys.iter()
            .map(|k| Write {
                tree: t,
                key: k,
                value: v,
                stamp,
            })
            .collect()
    };
    e.commit(&all(1, Some(b"v")), Default::default()).unwrap();
    e.commit(&all(2, None), Default::default()).unwrap();
    let store = e.store();
    let garbage = store.trees.garbage().unwrap();
    // Stamped deletes over the delete-stamped entries: each removes the
    // old stamp's garbage entry, at the left of the garbage tree, and adds
    // one at the right, so the left leaves empty. (A put would add its
    // version entry's garbage entry next to the one it removes.)
    let writes = all(10, None);
    let b = store.batch_bounds(&writes, 0).unwrap();
    let counted = store.leaf_changes(&writes, 0).of(garbage.id());
    let m = measure_batch(&e, &writes, 10);
    let (_, removed) = m.per_tree[&garbage.id()];
    assert!(removed > 0, "no garbage leaf was freed");
    assert!(
        removed <= counted.1,
        "{removed} removals, counted {}",
        counted.1
    );
    assert!(m.taken <= b.pages, "{} pages taken, bound {b:?}", m.taken);
    assert!(m.copies <= b.copies, "{} copies, bound {b:?}", m.copies);
    assert_eq!(m.reused, 0);
    println!(
        "{removed} garbage removals, {} pages taken, bounds {b:?}",
        m.taken
    );
}

/// rmp #135 (FINDING 956, defect 3): with no reader registered, a batch
/// that empties leaves and then needs pages does not take back a page it
/// freed (which it would have had to copy, beyond the copy bound's case
/// (4)); the pages come from the reserve, and copies stay within C.
#[test]
fn a_batch_never_takes_again_a_page_it_freed() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = e.create_trees(1).unwrap()[0];
    let old: Vec<Vec<u8>> = (0..2000u32)
        .map(|i| format!("a{i:06}").into_bytes())
        .collect();
    let new: Vec<Vec<u8>> = (0..1500u32)
        .map(|i| format!("b{i:06}").into_bytes())
        .collect();
    let value = vec![5u8; 900];
    let base: Vec<Write<'_>> = old
        .iter()
        .map(|k| Write {
            tree: t,
            key: k,
            value: Some(&value),
            stamp: 0,
        })
        .collect();
    e.commit(&base, Default::default()).unwrap();
    let mut writes: Vec<Write<'_>> = old[..1900]
        .iter()
        .map(|k| Write {
            tree: t,
            key: k,
            value: None,
            stamp: 0,
        })
        .collect();
    writes.extend(new.iter().map(|k| Write {
        tree: t,
        key: k,
        value: Some(&value),
        stamp: 0,
    }));
    let store = e.store();
    let b = store.batch_bounds(&writes, 0).unwrap();
    let m = measure_batch(&e, &writes, 1);
    let (_, removed) = m.per_tree[&t.id()];
    assert!(removed > 0, "no leaf was freed");
    assert_eq!(m.reused, 0, "a freed page was taken again");
    assert!(m.copies <= b.copies, "{} copies, bound {b:?}", m.copies);
    assert!(m.taken <= b.pages, "{} pages taken, bound {b:?}", m.taken);
}

/// rmp #130, #135 (AC 1): a large commit never fails after its commit
/// point for lack of memory. A transaction updating 400 nodes spills
/// (16 KiB quota), gives its write set's memory back as its commit would,
/// and commits on the large path with every byte of the cap held but
/// `free`, for `free` from 0 to 1.5 MiB in steps of 16 KiB (the reserve of
/// its apply, measured: about 1 MiB), so that the shortage falls on each
/// reservation in turn, the frame credit included. Each commit either fails with the
/// memory-limit error (51N72) and changes nothing, or commits every node;
/// the database stays usable and its integrity check passes every time.
#[test]
fn a_starved_large_commit_fails_before_its_commit_point_or_completes() {
    const N: usize = 400;
    let (_d, e) = db_with_cap(4 << 20);
    pause_gc(&e);
    crate::test_support::drop_default_lookups(&e);
    let l = e.token(TokenKind::Label, "S").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = graph(&mut tx);
    let ids: Vec<u64> = (0..N)
        .map(|_| tx.create_node(&g, &[l], &[(p, Value::Int(0))]).unwrap())
        .collect();
    tx.commit().unwrap();
    let value_of = |e: &Engine| -> Vec<Value> {
        labelled(e, l)
            .into_values()
            .map(|props| props.into_iter().find(|(k, _)| *k == p).unwrap().1)
            .collect()
    };
    let (mut failed, mut committed, mut round) = (0, 0, 0i64);
    for free in (0..=1536u64 << 10).step_by(16 << 10) {
        round += 1;
        let tx = with_quota(16 << 10, || {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            for &n in &ids {
                tx.set_property(&g, n, p, Value::Int(round)).unwrap();
            }
            assert!(tx.writes.spilled());
            // What the commit gives back first, given back now, so that
            // the hog below also holds it.
            tx.release_write_set_memory().unwrap();
            tx
        });
        let before = value_of(&e);
        e.checkpoint().unwrap();
        let mut hog = Vec::new();
        while let Ok(r) = e.pool().reserve(8192) {
            hog.push(r);
        }
        let mut give = free;
        while give > 0 && !hog.is_empty() {
            let r = hog.last_mut().unwrap();
            let k = give.min(r.bytes());
            r.shrink(k);
            give -= k;
            if r.bytes() == 0 {
                hog.pop();
            }
        }
        let r = tx.commit();
        drop(hog);
        assert!(
            !e.core().health.is_unusable(),
            "free {free}: unusable after {r:?}"
        );
        match r {
            Ok(_) => {
                committed += 1;
                assert!(
                    value_of(&e).iter().all(|v| *v == Value::Int(round)),
                    "free {free}"
                );
            }
            Err(Error::MemoryLimit { .. }) => {
                failed += 1;
                assert_eq!(
                    value_of(&e),
                    before,
                    "free {free}: a failed commit changed data"
                );
            }
            Err(x) => panic!("free {free}: {x:?}"),
        }
        let problems = e.check_integrity().unwrap();
        assert!(problems.is_empty(), "free {free}: {problems:?}");
    }
    println!(
        "starved large commits: {failed} failed cleanly, {committed} committed; \
         reserve (height, copies, frames, free before) {:?}, retried batches {}, frames grown from the credit {}",
        e.core().last_reserve.lock().unwrap(),
        e.core().large_retries.load(Ordering::Relaxed),
        e.pool().counts.credit_grows.load(Ordering::Relaxed)
    );
    assert!(committed > 0, "no starved commit completed");
    assert!(
        e.core().large_commits.load(Ordering::Relaxed) >= committed,
        "the commits took the small path"
    );
}

lpg_test! {
    /// rmp #137 (AC 1): concurrent readers never make a starved large commit
    /// fail after its commit point. The sweep of
    /// `a_starved_large_commit_fails_before_its_commit_point_or_completes`
    /// (400 nodes, a 4 MiB cap held but `free` bytes, `free` from 0 to
    /// 1.5 MiB in steps of 32 KiB) runs while two reader threads scan the
    /// nodes in transactions and a third pins the database's pages greedily:
    /// it adds pins until one is refused, then gives up half of them, and
    /// starts over after 64 pins, so that other threads try to pin
    /// every frame they can during the apply's batches. Each commit either fails with the
    /// memory-limit error (51N72) and changes nothing, or commits every node;
    /// the database stays usable and its integrity check passes every time. A
    /// reader's operation either succeeds, seeing all 400 nodes, or fails with
    /// the memory-limit error. Pins of other threads were admitted and
    /// refused while a frame credit was set: the readers did overlap the
    /// applies.
    fn a_starved_large_commit_with_concurrent_readers_fails_before_its_commit_point_or_completes(ctx) {
        const N: usize = 400;
        const WINDOW: usize = 64;
        let (_d, e) = db_with_cap(4 << 20);
        pause_gc(&e);
        crate::test_support::drop_default_lookups(&e);
        let l = e.token(TokenKind::Label, "S").unwrap();
        let p = e.token(TokenKind::PropertyKey, "p").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let ids: Vec<u64> = (0..N)
            .map(|_| tx.create_node(&g, &[l], &[(p, Value::Int(0))]).unwrap())
            .collect();
        tx.commit().unwrap();
        // About 200 pages of filler in a tree of its own, so that the pinning
        // thread can hold more distinct frames than the pool's minimum.
        let filler = e.create_trees(1).unwrap()[0];
        let value = vec![7u8; 1000];
        for chunk in 0..15u32 {
            let keys: Vec<Vec<u8>> = (0..100u32)
                .map(|i| format!("f{:06}", chunk * 100 + i).into_bytes())
                .collect();
            let writes: Vec<Write<'_>> = keys
                .iter()
                .map(|k| Write {
                    tree: filler,
                    key: k,
                    value: Some(&value),
                    stamp: 0,
                })
                .collect();
            e.commit(&writes, Default::default()).unwrap();
        }
        e.checkpoint().unwrap();
        // Pages with a valid image now; they keep one (pages are written
        // sealed, and a freed page keeps its old image).
        let mut buf = vec![0u8; crate::storage::page::PAGE_SIZE];
        let valid: Vec<u64> = (1..e.data().page_count())
            .filter(|&q| e.data().read_page_unverified(q, &mut buf).unwrap())
            .collect();
        assert!(valid.len() > 2 * WINDOW, "{} valid pages", valid.len());
        let value_of = |e: &Engine| -> Vec<Value> {
            labelled(e, l)
                .into_values()
                .map(|props| props.into_iter().find(|(k, _)| *k == p).unwrap().1)
                .collect()
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let reads = std::sync::atomic::AtomicU64::new(0);
        let refusals = std::sync::atomic::AtomicU64::new(0);
        let memory_limit = |r: &Error| matches!(r, Error::MemoryLimit { .. });
        let (mut failed, mut committed) = (0, 0);
        /// Stops the readers when dropped, also when an assertion of the
        /// committing thread fails, so that the scope can end.
        struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let mut rng = ctx.stream("fetcher");
        std::thread::scope(|s| {
            let _stop = Stop(&stop);
            for _ in 0..2 {
                s.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        let r = (|| -> crate::storage::error::Result<usize> {
                            let mut tx = e.begin(Isolation::Snapshot)?;
                            let g = tx.graph(DEFAULT_GRAPH_ID)?;
                            let mut n = 0;
                            tx.scan_prefix(g.nodes, b"", |_, _| {
                                n += 1;
                                true
                            })?;
                            Ok(n)
                        })();
                        match r {
                            Ok(n) => {
                                assert_eq!(n, N, "a reader saw {n} nodes");
                                reads.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(x) if memory_limit(&x) => {
                                refusals.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(x) => panic!("reader: {x:?}"),
                        }
                    }
                });
            }
            s.spawn(|| {
                let mut window = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    if window.len() == WINDOW {
                        window.clear();
                    }
                    let q = valid[rng.random_range(0..valid.len())];
                    match e.pool().fetch(q) {
                        Ok(pin) => window.push(pin),
                        Err(x) if memory_limit(&x) => {
                            refusals.fetch_add(1, Ordering::Relaxed);
                            // A refused reader gives up pins.
                            window.truncate(window.len() / 2);
                        }
                        Err(x) => panic!("pinner: {x:?}"),
                    }
                }
            });
            for (i, free) in (0..=1536u64 << 10).step_by(32 << 10).enumerate() {
                let round = i as i64 + 1;
                let tx = with_quota(16 << 10, || {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let g = graph(&mut tx);
                    for &n in &ids {
                        tx.set_property(&g, n, p, Value::Int(round)).unwrap();
                    }
                    assert!(tx.writes.spilled());
                    tx.release_write_set_memory().unwrap();
                    tx
                });
                let before = value_of(&e);
                let mut hog = Vec::new();
                while let Ok(r) = e.pool().reserve(8192) {
                    hog.push(r);
                }
                let mut give = free;
                while give > 0 && !hog.is_empty() {
                    let r = hog.last_mut().unwrap();
                    let k = give.min(r.bytes());
                    r.shrink(k);
                    give -= k;
                    if r.bytes() == 0 {
                        hog.pop();
                    }
                }
                let r = tx.commit();
                drop(hog);
                assert!(
                    !e.core().health.is_unusable(),
                    "free {free}: unusable after {r:?}"
                );
                match r {
                    Ok(_) => {
                        committed += 1;
                        assert!(
                            value_of(&e).iter().all(|v| *v == Value::Int(round)),
                            "free {free}"
                        );
                    }
                    Err(Error::MemoryLimit { .. }) => {
                        failed += 1;
                        assert_eq!(
                            value_of(&e),
                            before,
                            "free {free}: a failed commit changed data"
                        );
                    }
                    Err(x) => panic!("free {free}: {x:?}"),
                }
                // The filler tree has no catalog definition.
                let problems = e.check_integrity_except(&[filler.id()]).unwrap();
                assert!(problems.is_empty(), "free {free}: {problems:?}");
            }
        });
        let counts = &e.pool().counts;
        let (admitted, refused) = (
            counts.admitted.load(Ordering::Relaxed),
            counts.refused.load(Ordering::Relaxed),
        );
        println!(
            "starved large commits with readers: {failed} failed cleanly, {committed} committed; \
             reader operations {} succeeded, {} refused; pins beside a credit {admitted} admitted, \
             {refused} refused; activation waits {}; retried batches {}; frames grown from the credit {}",
            reads.load(Ordering::Relaxed),
            refusals.load(Ordering::Relaxed),
            counts.activation_waits.load(Ordering::Relaxed),
            e.core().large_retries.load(Ordering::Relaxed),
            counts.credit_grows.load(Ordering::Relaxed),
        );
        assert!(committed > 0, "no starved commit completed");
        assert!(
            e.core().large_commits.load(Ordering::Relaxed) >= committed,
            "the commits took the small path"
        );
        assert!(
            admitted > 0 && refused > 0,
            "the readers did not overlap the applies"
        );
        assert!(
            reads.load(Ordering::Relaxed) > 0,
            "no reader operation succeeded"
        );
        assert!(!e.core().health.is_unusable());
    }
}

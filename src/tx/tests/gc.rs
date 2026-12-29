//! Garbage collection and page reuse (TS-14, TS-05, rmp #29). The tests
//! pause the collector's own passes and run [`crate::tx::gc::pass`] at
//! chosen points.

use super::*;
use crate::storage::btree::DIRECTORY;
use crate::storage::btree::node;
use crate::storage::error::Error;
use crate::storage::fault::Crash;
use crate::storage::page::{self, PageType};
use crate::test_support::lpg_test;
use crate::tx::gc::pass;

fn gc(e: &Engine) -> crate::tx::gc::Pass {
    pass(e.core()).unwrap()
}

fn check(e: &Engine) {
    let r = e.store().check().unwrap();
    assert!(r.is_ok(), "{:?}", r.problems);
}

/// Every entry of the garbage tree (TS-14 Garbage tree), decoded as
/// `(deleted_ts, tree, key)`.
pub(super) fn garbage_entries(e: &Engine) -> Vec<(u64, u64, Vec<u8>)> {
    let store = e.store();
    let g = store
        .trees
        .garbage()
        .expect("the garbage tree is known after open");
    let mut out = Vec::new();
    store
        .scan_prefix(g, b"", |k, _| {
            let (d, t, key) = crate::storage::btree::decode_garbage_key(k).unwrap();
            out.push((d, t, key.to_vec()));
            true
        })
        .unwrap();
    out
}

fn free_pages(e: &Engine) -> Vec<u64> {
    e.store().lock().free_list().pages().collect()
}

/// The leaves of `t`, each as its entries' keys and stamps, decoded from
/// the pages.
fn leaves(e: &Engine, t: Tree) -> Vec<Vec<(Vec<u8>, Stamps)>> {
    let mut out = Vec::new();
    let mut stack = vec![t.root()];
    while let Some(p) = stack.pop() {
        let pin = e.pool().fetch(p).unwrap();
        let g = pin.read().unwrap();
        match page::page_type(&g) {
            Some(PageType::Inner) => {
                stack.push(node::leftmost(&g));
                node::inner_entries(&g, |_, c| stack.push(c)).unwrap();
            }
            Some(PageType::Leaf) => {
                let mut l = Vec::new();
                node::leaf_entries(&g, |_, en| l.push((en.key.to_vec(), en.stamps))).unwrap();
                out.push(l);
            }
            other => panic!("page {p} of tree {} is {other:?}", t.id()),
        }
    }
    out
}

/// An old version a running snapshot needs is never removed; once that
/// transaction ends, a pass removes its version entry (TS-06), with the
/// overflow chain it owns, and the integrity check passes after each pass.
#[test]
fn an_old_version_is_kept_while_a_snapshot_needs_it_and_removed_after() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    let big = vec![1u8; 5000];
    commit_puts(&e, t, &[(b"k", &big)]);
    let mut r = e.begin(Isolation::Snapshot).unwrap();
    commit_puts(&e, t, &[(b"k", b"v2")]);
    assert_eq!(version_entries(&e), 1);
    let free = free_pages(&e).len();
    for _ in 0..3 {
        let p = gc(&e);
        assert_eq!(p.removed, 0);
        assert!(p.horizon <= r.snapshot());
        assert_eq!(r.get(t, b"k").unwrap(), Some(big.clone()));
        check(&e);
    }
    r.commit().unwrap();
    assert_eq!(gc(&e).removed, 1);
    assert_eq!(version_entries(&e), 0);
    // The value's chain, 5 000 bytes in one overflow page, is free again.
    assert_eq!(free_pages(&e).len(), free + 1);
    check(&e);
    assert_eq!(read(&e, t, b"k"), Some(b"v2".to_vec()));
}

/// The collector's thread runs a pass after commits: with no snapshot left,
/// the version entry a commit created is removed without a pass by the
/// test.
#[test]
fn the_collector_removes_old_versions_after_commits() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(b"k", b"v1")]);
    commit_puts(&e, t, &[(b"k", b"v2")]);
    // Woken by the commits; polled without timing.
    crate::test_support::wait_until("the collector removes the old version", || {
        version_entries(&e) == 0
    });
    assert_eq!(read(&e, t, b"k"), Some(b"v2".to_vec()));
}

/// A delete-stamped entry is removed physically only after every older
/// snapshot has ended, and the integrity check passes after each pass.
#[test]
fn a_deleted_entry_is_removed_only_after_older_snapshots_end() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    commit_puts(&e, t, &[(b"a", b"1"), (b"k", b"2")]);
    let mut r = e.begin(Isolation::Snapshot).unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.delete(t, b"k").unwrap());
    let d = tx.commit().unwrap().unwrap();
    for _ in 0..2 {
        assert_eq!(gc(&e).removed, 0);
        check(&e);
        let k = raw(&e, t).into_iter().find(|(k, _, _)| k == b"k").unwrap();
        assert_eq!(k.2.deleted, d);
        assert_eq!(r.get(t, b"k").unwrap(), Some(b"2".to_vec()));
    }
    assert_eq!(read(&e, t, b"k"), None);
    r.commit().unwrap();
    let p = gc(&e);
    assert_eq!(p.removed, 1);
    assert!(p.group.is_some());
    check(&e);
    assert_eq!(raw(&e, t).len(), 1);
}

/// TS-05 Reuse with MVCC: a commit's delete frees no page, so a page whose
/// entries an older snapshot still reads is never freed or reused while it
/// runs. Once it ends, the collector removes the entries, frees the emptied
/// leaves, and a later commit reuses them.
#[test]
fn pages_are_freed_and_reused_only_after_older_snapshots_end() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    let v = vec![3u8; 200];
    let keys: Vec<[u8; 4]> = (0..400u32).map(u32::to_be_bytes).collect();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            tx.put(t, k, &v).unwrap();
        }
        tx.commit().unwrap();
    }
    assert!(leaves(&e, t).len() > 5);
    let mut r = e.begin(Isolation::Snapshot).unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for k in &keys {
        tx.delete(t, k).unwrap();
    }
    tx.commit().unwrap();
    let free = free_pages(&e);
    assert_eq!(gc(&e).removed, 0);
    assert_eq!(
        free_pages(&e),
        free,
        "no page freed while the snapshot runs"
    );
    assert_eq!(all(&mut r, t).len(), 400);
    r.commit().unwrap();
    assert_eq!(gc(&e).removed, 400);
    check(&e);
    let freed: Vec<u64> = free_pages(&e)
        .into_iter()
        .filter(|p| !free.contains(p))
        .collect();
    assert!(freed.len() >= 5, "{freed:?}");
    // A later commit takes freed pages instead of growing the file.
    let count = e.data().page_count();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            tx.put(t, k, &v).unwrap();
        }
        tx.commit().unwrap();
    }
    assert_eq!(e.data().page_count(), count);
    let reused = freed.iter().filter(|p| !free_pages(&e).contains(p)).count();
    assert!(
        reused >= 5,
        "{reused} of {} freed pages reused",
        freed.len()
    );
    check(&e);
}

/// A WAL group that holds only a garbage-collection batch becomes durable
/// without a commit, records an empty range of commit timestamps, and is
/// replayed by recovery: after a crash that drops every unsynced write of
/// the data file, the removed entries are still gone.
#[test]
fn a_group_of_only_collector_changes_is_durable_and_replayed() {
    let d = graph_dir();
    let f = crate::tx::commit::tests::fault();
    let t;
    {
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
        t = tree(&e);
        commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
        e.checkpoint().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.delete(t, b"a").unwrap();
        tx.delete(t, b"c").unwrap();
        let ts = tx.commit().unwrap().unwrap();
        let from = e.wal().durable_lsn();
        let p = gc(&e);
        assert_eq!(p.removed, 2);
        let seq = p.group.expect("the batch joined a group");
        e.wal().wait_durable(seq).unwrap();
        let mut scan = crate::storage::wal::tests::DurableScan::new(d.path(), 1, from);
        scan.advance();
        let g = scan
            .groups
            .last()
            .expect("the collector's group is durable");
        assert!(!g.pages.is_empty());
        assert!(
            g.record.first_ts > g.record.counters.commit_ts,
            "{:?}",
            g.record
        );
        assert_eq!(g.record.counters.commit_ts, ts);
        drop(e);
    }
    f.crash(Crash::DropAll).unwrap();
    let e = Engine::open_tuned(
        d.path(),
        f.clone(),
        CAP,
        Arc::new(RecordingSink::default()),
        tuning(),
    )
    .unwrap();
    assert!(e.recovered().groups >= 2);
    let keys: Vec<Vec<u8>> = raw(&e, t).into_iter().map(|(k, _, _)| k).collect();
    assert_eq!(keys, vec![b"b".to_vec()]);
    check(&e);
    e.close().unwrap();
}

/// A leaf with room is changed in place and keeps its stamps; once one has
/// no room it is rewritten (rmp #500), and holds no `created_ts` at or below
/// the horizon of the rewrite: decoded from the page, every entry the
/// rewrite kept is frozen, and only the newer entry carries its stamp. While an
/// older snapshot runs, the horizon is below the stamps, which stay.
#[test]
fn a_rewritten_leaf_holds_no_created_stamp_at_or_below_the_horizon() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    let keys: Vec<[u8; 2]> = (0..50u16).map(u16::to_be_bytes).collect();
    // An older snapshot keeps the horizon below ts1.
    let old = e.begin(Isolation::Snapshot).unwrap();
    let ts1 = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            tx.put(t, k, b"x").unwrap();
        }
        tx.commit().unwrap().unwrap()
    };
    let leaf = |e: &Engine| {
        let l = leaves(e, t);
        assert_eq!(l.len(), 1, "one root leaf");
        l.into_iter().next().unwrap()
    };
    assert!(leaf(&e).iter().all(|(_, s)| s.created == ts1));
    assert!(old.snapshot() < ts1);
    let ts2 = commit_puts(&e, t, &[(b"zz", b"y")]);
    let l = leaf(&e);
    assert!(
        l.iter()
            .filter(|(k, _)| k != b"zz")
            .all(|(_, s)| s.created == ts1)
    );
    drop(old);
    // No snapshot is left, so the horizon is ts2, but the leaf has room: it
    // is changed in place and keeps its stamps.
    assert_eq!(e.wal().published(), ts2);
    let ts3 = commit_puts(&e, t, &[(b"zy", b"z")]);
    assert!(leaf(&e).iter().any(|(k, s)| k == b"zy" && s.created == ts3));
    assert_eq!(
        leaf(&e).iter().filter(|(_, s)| s.created == ts1).count(),
        50
    );
    // The first commit that finds it full rewrites it, and only its own
    // entry is above the horizon then, the last commit before it.
    let mut n = 0u16;
    let l = loop {
        let horizon = e.wal().published();
        let k = [b"zz", &n.to_be_bytes()[..]].concat();
        let ts = commit_puts(&e, t, &[(&k, &[7; 20])]);
        n += 1;
        let l = leaf(&e);
        if l.iter().any(|(_, s)| s.created == ts1) {
            continue;
        }
        assert_eq!(horizon, ts - 1);
        let stamped: Vec<_> = l.iter().filter(|(_, s)| s.created != 0).collect();
        assert_eq!(stamped.len(), 1, "{stamped:?}");
        assert_eq!((&stamped[0].0, stamped[0].1.created), (&k, ts));
        break l;
    };
    assert_eq!(l.len(), 52 + usize::from(n));
    // Frozen entries are visible to every snapshot.
    let mut r = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(all(&mut r, t).len(), l.len());
}

/// rmp #500: the version entry of a value whose creation stamp every snapshot
/// sees starts without that stamp, while the entries beside it, which the
/// update does not touch, keep theirs. A stamp above the horizon stays.
#[test]
fn a_new_version_entry_takes_no_frozen_stamp() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = tree(&e);
    let ts1 = commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"1")]);
    let versions = |e: &Engine| -> Vec<(u64, u64)> {
        raw(e, t)
            .iter()
            .filter(|(.., s)| s.version)
            .map(|(.., s)| (s.created, s.deleted))
            .collect()
    };
    let ts2 = commit_puts(&e, t, &[(b"a", b"2")]);
    assert_eq!(versions(&e), [(0, ts2)]);
    let beside = raw(&e, t).into_iter().find(|(k, ..)| k == b"b").unwrap();
    assert_eq!(beside.2.created, ts1);
    // A snapshot at `ts2` holds the horizon at `ts2`, below the next stamp.
    let old = e.begin(Isolation::Snapshot).unwrap();
    let ts3 = commit_puts(&e, t, &[(b"a", b"3")]);
    let ts4 = commit_puts(&e, t, &[(b"a", b"4")]);
    assert_eq!(versions(&e), [(ts3, ts4), (0, ts3), (0, ts2)]);
    drop(old);
}

/// rmp #500: updates that keep the stamps of a leaf until it is full use no
/// more pages than updates that drop them at every change of the leaf. The
/// same commits run on two databases, with collector passes between them:
/// the pages in use are counted after each round, and the entries that a
/// reader sees are the same.
#[test]
fn kept_stamps_take_no_page_that_dropped_ones_would_not() {
    use crate::storage::btree::with_eager_freeze;
    const KEYS: u32 = 6_000;
    let dbs = [db(), db()];
    let mut trees = Vec::new();
    for (_, e) in &dbs {
        pause_gc(e);
        let t = tree(e);
        write_range(e, t, 0..KEYS, false);
        trees.push(t);
    }
    let used = |e: &Engine| e.data().page_count() - free_pages(e).len() as u64;
    let start = used(&dbs[0].1);
    let mut kept = 0;
    for round in 0..12u32 {
        let mut counts = Vec::new();
        for (i, (_, e)) in dbs.iter().enumerate() {
            with_eager_freeze(i == 1, || {
                for c in 0..200u32 {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    for j in 0..5u32 {
                        let k = (round * 1_009 + c * 37 + j * 1_201) % KEYS;
                        let v = vec![j as u8; ((k + round * 13) % 60) as usize];
                        tx.put(trees[i], &k.to_be_bytes(), &v).unwrap();
                    }
                    tx.commit().unwrap();
                }
                gc(e);
            });
            counts.push(used(e));
        }
        assert!(counts[0] <= counts[1], "round {round}: {counts:?}");
        let stamped = |e: &Engine, t| raw(e, t).iter().filter(|(.., s)| s.created != 0).count();
        kept = kept.max(stamped(&dbs[0].1, trees[0]) - stamped(&dbs[1].1, trees[1]));
        eprintln!("round {round}: pages in use {counts:?}, {start} at first");
    }
    assert!(kept > 1_000, "only {kept} stamps were kept");
    let seen: Vec<_> = (0..2)
        .map(|i| {
            all(
                &mut dbs[i].1.begin(Isolation::Serializable).unwrap(),
                trees[i],
            )
        })
        .collect();
    assert!(seen[0] == seen[1], "the entries differ");
    assert!(used(&dbs[0].1) > start, "no leaf split");
    for (_, e) in &dbs {
        check(e);
    }
}

/// The pages of a dropped tree return to the free list once the horizon
/// passes the drop: not while an older snapshot can still read the tree,
/// which it does; then its directory entry is gone, its pages are free, the
/// integrity check passes, and a later snapshot finds the tree dropped.
#[test]
fn the_pages_of_a_dropped_tree_are_freed_after_the_horizon_passes() {
    let (_d, e) = db();
    let t = tree(&e);
    let other = tree(&e);
    pause_gc(&e);
    let v = vec![9u8; 3000]; // overflow chains too
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for i in 0..300u32 {
            tx.put(
                t,
                &i.to_be_bytes(),
                &v[..if i % 10 == 0 { 3000 } else { 100 }],
            )
            .unwrap();
        }
        tx.put(other, b"keep", b"1").unwrap();
        tx.commit().unwrap();
    }
    let tree_pages = leaves(&e, t).len();
    assert!(tree_pages > 3);
    let mut r = e.begin(Isolation::Snapshot).unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.drop_tree(t).unwrap();
    let d = tx.commit().unwrap().unwrap();
    assert_eq!(e.store().tree_status(t.id()).unwrap(), Some((t, d)));
    let free = free_pages(&e);
    assert_eq!(gc(&e).trees, 0);
    assert_eq!(free_pages(&e), free);
    assert_eq!(all(&mut r, t).len(), 300);
    check(&e);
    // A snapshot at or after the drop cannot use the tree.
    let mut late = e.begin(Isolation::Serializable).unwrap();
    assert!(matches!(late.get(t, b"x"), Err(Error::TreeDropped(_))));
    drop(late);
    r.commit().unwrap();
    let p = gc(&e);
    assert_eq!(p.trees, 1);
    assert_eq!(e.store().tree_status(t.id()).unwrap(), None);
    let freed = free_pages(&e).len() - free.len();
    assert!(freed > tree_pages, "{freed} pages freed");
    check(&e);
    assert_eq!(read(&e, other, b"keep"), Some(b"1".to_vec()));
    let mut dir = Vec::new();
    e.store()
        .scan_prefix(DIRECTORY, b"", |k, _| {
            dir.push(k.to_vec());
            true
        })
        .unwrap();
    assert!(!dir.contains(&t.id().to_be_bytes().to_vec()));
}

/// A clean close runs a last pass: the next open finds no delete-stamped
/// entry and no dropped tree left (TS-14; `tx::gc`).
#[test]
fn a_clean_close_leaves_no_garbage_behind() {
    let d = graph_dir();
    let (t, gone);
    {
        let e = Engine::create_tuned(
            d.path(),
            no_flush(),
            CAP,
            crate::test_support::OWNER,
            Arc::new(RecordingSink::default()),
            tuning(),
        )
        .unwrap();
        pause_gc(&e);
        t = tree(&e);
        gone = tree(&e);
        commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
        commit_puts(&e, gone, &[(b"x", b"1")]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.delete(t, b"a").unwrap();
        tx.drop_tree(gone).unwrap();
        tx.commit().unwrap();
        e.close().unwrap();
    }
    let e = reopen(d.path());
    assert!(e.recovered().clean);
    assert_eq!(raw(&e, t).len(), 1);
    assert_eq!(e.store().tree_status(gone.id()).unwrap(), None);
    check(&e);
    e.close().unwrap();
}

/// After a crash, the collector's first pass, which its thread runs at
/// once, finds the delete stamps and dropped trees through the garbage
/// tree (rmp #80).
#[test]
fn after_a_crash_the_collector_finds_the_garbage_again() {
    let d = graph_dir();
    let (t, gone);
    {
        let e = Engine::create_tuned(
            d.path(),
            no_flush(),
            CAP,
            crate::test_support::OWNER,
            Arc::new(RecordingSink::default()),
            tuning(),
        )
        .unwrap();
        pause_gc(&e);
        t = tree(&e);
        gone = tree(&e);
        commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
        commit_puts(&e, gone, &[(b"x", b"1")]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.delete(t, b"a").unwrap();
        tx.drop_tree(gone).unwrap();
        tx.commit().unwrap();
        drop(e);
    }
    let e = reopen(d.path());
    assert!(!e.recovered().clean);
    // The thread's first pass, observed without timing.
    crate::test_support::wait_until(
        "the collector frees the dropped tree and the deleted entry",
        || e.store().tree_status(gone.id()).unwrap().is_none() && raw(&e, t).len() == 1,
    );
    check(&e);
    e.close().unwrap();
}

/// While a database is open, its threads include `lpg-gc` (TS-02). A
/// spawned thread sets its own name when it starts, so the test polls for
/// it (as `the_wal_writer_and_checkpointer_threads_are_named`); after close
/// the thread is gone. Close joins it, but `pthread_join` returns when the
/// kernel clears the thread's `clear_child_tid` word, in `exit_mm`, before
/// `exit_notify` removes its `/proc/self/task` entry (Linux v7.0
/// `kernel/exit.c:964, 988`, `kernel/fork.c:1472-1479`; `set_tid_address(2)`).
/// So the test polls for the entry to go too (Round C audit N1: listed
/// after close in 30 of 3 200 runs at 32 at once).
#[test]
fn the_collector_thread_runs_while_the_database_is_open() {
    let gc_named = || {
        crate::test_support::thread_names()
            .iter()
            .any(|n| n == "lpg-gc")
    };
    let (_d, e) = db();
    crate::test_support::wait_until("the lpg-gc thread is named", gc_named);
    e.close().unwrap();
    crate::test_support::wait_until("the lpg-gc thread is gone", || !gc_named());
}

/// Commits 400 entries into `t` (several leaves), then drops `t`, with
/// the collector paused.
fn fill_and_drop(e: &Engine, t: Tree) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for i in 0..400u32 {
        tx.put(t, &i.to_be_bytes(), &[7u8; 100]).unwrap();
    }
    tx.commit().unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.drop_tree(t).unwrap();
    tx.commit().unwrap();
}

/// Every page of the free list is listed once.
fn assert_free_list_distinct(e: &Engine) {
    let free = free_pages(e);
    let mut s = free.clone();
    s.sort_unstable();
    s.dedup();
    assert_eq!(free.len(), s.len(), "a page is in the free list twice");
}

/// Two passes over the same garbage, a dropped tree and a delete-stamped
/// entry, collect each once (audit Round A, P1: "page 2 is in two places:
/// Free and Free"): the first consumes their garbage entries, so the
/// second finds nothing and frees no page again.
#[test]
fn a_tree_and_an_entry_are_collected_once() {
    let (_d, e) = db();
    let t = tree(&e);
    let u = tree(&e);
    pause_gc(&e);
    commit_puts(&e, u, &[(b"a", b"1"), (b"b", b"2")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.delete(u, b"a").unwrap();
    tx.commit().unwrap();
    fill_and_drop(&e, t);
    assert_eq!(garbage_entries(&e).len(), 2);
    let p = gc(&e);
    assert_eq!((p.trees, p.removed), (1, 1));
    let free = free_pages(&e);
    let p = gc(&e);
    assert_eq!((p.trees, p.removed, p.group), (0, 0, None));
    assert_eq!(free_pages(&e), free);
    assert_eq!(e.store().tree_status(t.id()).unwrap(), None);
    assert_eq!(raw(&e, u).len(), 1);
    assert!(garbage_entries(&e).is_empty());
    check(&e);
    assert_free_list_distinct(&e);
}

/// A key deleted, then put again, is kept by the pass that finds its old
/// delete stamp queued (audit Round A, M11): the pass removes an entry
/// only if it still carries a delete stamp at or below the horizon. The
/// put kept the deleted entry as a version entry (TS-06, rmp #77), which
/// the same pass removes.
#[test]
fn a_key_put_again_after_its_delete_survives_the_pass() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    commit_puts(&e, t, &[(b"k", b"1")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.delete(t, b"k").unwrap();
    tx.commit().unwrap();
    commit_puts(&e, t, &[(b"k", b"2")]);
    // The delete stamp moved to the version entry, and its garbage entry
    // with it (TS-14 Garbage tree).
    assert_eq!(garbage_entries(&e).len(), 1);
    assert_eq!(version_entries(&e), 1);
    check(&e);
    let p = gc(&e);
    assert_eq!(p.removed, 1);
    assert_eq!(version_entries(&e), 0);
    assert_eq!(read(&e, t, b"k"), Some(b"2".to_vec()));
    check(&e);
}

/// A crashed database with one delete-stamped entry left in `t`.
fn crashed_with_garbage(d: &std::path::Path) -> Tree {
    let e = Engine::create_tuned(
        d,
        no_flush(),
        CAP,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
        tuning(),
    )
    .unwrap();
    pause_gc(&e);
    let t = tree(&e);
    commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.delete(t, b"a").unwrap();
    tx.commit().unwrap();
    drop(e);
    t
}

/// A crash-open whose collector thread never ran a pass closes cleanly:
/// the clean-shutdown flag no longer depends on a seed scan (rmp #80). The
/// close's last pass, the only one, removes the deleted entry through the
/// garbage tree.
#[test]
fn a_crash_open_closes_cleanly_without_a_seed_scan() {
    let d = graph_dir();
    let t = crashed_with_garbage(d.path());
    let paused = || crate::tx::gc::PAUSED_AT_START.lock().unwrap();
    paused().push(d.path().to_path_buf());
    let e = reopen(d.path());
    assert!(!e.recovered().clean);
    assert_eq!(raw(&e, t).len(), 2);
    // The close's last pass is the only one: it removes the entry.
    e.close().unwrap();
    paused().retain(|p| p != d.path());
    let e = reopen(d.path());
    assert!(e.recovered().clean);
    assert_eq!(raw(&e, t).len(), 1);
    assert!(garbage_entries(&e).is_empty());
    check(&e);
    e.close().unwrap();
}

/// A last pass that fails at close with the database usable (here
/// `MemoryLimit` from the page-copy fail point, TS-30 R10) does not fail
/// the close (audit Round A). The flag is set: the garbage stays in the
/// garbage tree, and the next open's first pass removes it (rmp #80).
#[test]
fn a_failed_last_pass_still_closes_cleanly() {
    let d = graph_dir();
    let t;
    {
        let e = Engine::create_tuned(
            d.path(),
            no_flush(),
            CAP,
            crate::test_support::OWNER,
            Arc::new(RecordingSink::default()),
            tuning(),
        )
        .unwrap();
        pause_gc(&e);
        t = tree(&e);
        commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.delete(t, b"a").unwrap();
        tx.commit().unwrap();
        let pool = e.pool();
        pool.fail_copy.store(
            pool.copy_calls.load(crate::sync::atomic::Ordering::SeqCst) + 1,
            crate::sync::atomic::Ordering::SeqCst,
        );
        e.close().unwrap();
    }
    let e = reopen(d.path());
    assert!(e.recovered().clean);
    // A clean open runs no first pass: the next pass removes the entry.
    assert_eq!(garbage_entries(&e).len(), 1);
    pause_gc(&e);
    assert_eq!(gc(&e).removed, 1);
    assert_eq!(raw(&e, t).len(), 1);
    check(&e);
    e.close().unwrap();
}

/// Audit F3 (rmp #35): a pass that fails, here with `MemoryLimit` before
/// its first read (the error `Pool::fetch` gives when every frame is
/// pinned or dirty, TS-30 R10), leaves its garbage entries: the next pass
/// removes the delete-stamped entry and frees the dropped tree, and the
/// integrity check passes.
#[test]
fn a_failed_pass_leaves_its_work_for_the_next_pass() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = tree(&e);
    let gone = tree(&e);
    commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
    commit_puts(&e, gone, &[(b"x", b"1")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.delete(t, b"a").unwrap();
    tx.drop_tree(gone).unwrap();
    tx.commit().unwrap();
    e.core()
        .mvcc
        .gc_fail_read
        .store(true, crate::sync::atomic::Ordering::SeqCst);
    let r = pass(e.core());
    assert!(matches!(r, Err(Error::MemoryLimit { .. })), "{r:?}");
    assert_eq!(raw(&e, t).len(), 2);
    assert!(e.store().tree_status(gone.id()).unwrap().is_some());
    let p = gc(&e);
    assert_eq!((p.removed, p.trees), (1, 1), "{p:?}");
    assert_eq!(raw(&e, t).len(), 1);
    assert!(e.store().tree_status(gone.id()).unwrap().is_none());
    let problems = e.check_integrity_except(&[t.id()]).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
}

/// rmp #378: at a small memory cap a pass neither fails for want of frames
/// nor takes every frame from a reader beside it. The entries of one chunk
/// lie in 256 leaves, which with their undo copies are the whole cap, so
/// one batch of the chunk could never succeed: each pass failed and, while
/// it ran, refused the reads of others.
#[test]
fn a_pass_at_a_small_cap_removes_everything_and_leaves_frames_to_readers() {
    const N: u32 = 2 * crate::tx::gc::CHUNK as u32;
    let (_d, e) = db_with_cap(4 << 20);
    pause_gc(&e);
    let (t, read) = (tree(&e), tree(&e));
    // Four entries to a leaf.
    let value = [7u8; 1_900];
    for t in [t, read] {
        for first in (0..N).step_by(64) {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            for i in first..first + 64 {
                tx.put(t, &i.to_be_bytes(), &value).unwrap();
            }
            tx.commit().unwrap();
        }
    }
    for first in (0..N).step_by(64) {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        for i in first..first + 64 {
            tx.delete(t, &i.to_be_bytes()).unwrap();
        }
        tx.commit().unwrap();
    }
    let done = std::sync::atomic::AtomicBool::new(false);
    let scan = || {
        let mut n = 0;
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        tx.scan_prefix(read, b"", |_, _| {
            n += 1;
            true
        })
        .map(|_| n)
    };
    let p = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                assert_eq!(scan().unwrap(), N);
            }
        });
        let p = pass(e.core());
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        reader.join().unwrap();
        p.unwrap()
    });
    assert_eq!(p.removed, N as usize);
    assert!(raw(&e, t).is_empty());
    assert!(garbage_entries(&e).is_empty());
    check(&e);
    e.close().unwrap();
}

/// The storage of a crash test in `dir` (TS-30): a fault storage over the
/// file system, whose crash drops every unsynced write. On persistent
/// storage (`LPG_LAB_EXT4`, [`crate::test_support::test_dirs`]) its syncs
/// reach the device; in `/tmp/lpgram`, a `tmpfs`, they skip it.
fn crash_fault(dir: &std::path::Path) -> Arc<crate::storage::fault::FaultStorage> {
    let f = Arc::new(crate::storage::fault::FaultStorage::new(Box::new(
        crate::storage::FsStorage,
    )));
    if dir.starts_with(crate::test_support::GRAPH_DIR) {
        f.skip_device_sync();
    }
    f
}

/// Creates a database at `dir` on `f`.
fn create_on(dir: &std::path::Path, f: &Arc<crate::storage::fault::FaultStorage>) -> Engine {
    Engine::create_tuned(
        dir,
        f.clone(),
        CAP,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
        tuning(),
    )
    .unwrap()
}

/// Opens the database at `dir` on `f` with its collector paused from the
/// start (`gc::PAUSED_AT_START`): no pass runs unless the test runs it.
fn open_paused(dir: &std::path::Path, f: &Arc<crate::storage::fault::FaultStorage>) -> Engine {
    crate::tx::gc::PAUSED_AT_START
        .lock()
        .unwrap()
        .push(dir.to_path_buf());
    let e = Engine::open_tuned(
        dir,
        f.clone(),
        CAP,
        Arc::new(RecordingSink::default()),
        tuning(),
    )
    .unwrap();
    // The thread reads the list when it starts, after open returns.
    crate::test_support::wait_until("the collector starts paused", || {
        *e.core().mvcc.gc_paused.lock().unwrap()
    });
    crate::tx::gc::PAUSED_AT_START
        .lock()
        .unwrap()
        .retain(|p| p != dir);
    e
}

/// Every page of `t`, its overflow pages included, read through the pool.
fn tree_pages(e: &Engine, t: Tree) -> Vec<u64> {
    let mut out = Vec::new();
    let mut stack = vec![t.root()];
    while let Some(p) = stack.pop() {
        out.push(p);
        let pin = e.pool().fetch(p).unwrap();
        let g = pin.read().unwrap();
        match page::page_type(&g) {
            Some(PageType::Inner) => {
                stack.push(node::leftmost(&g));
                node::inner_entries(&g, |_, c| stack.push(c)).unwrap();
            }
            Some(PageType::Leaf) => {
                node::leaf_entries(&g, |_, en| {
                    if let node::Value::Overflow { first, .. } = en.value {
                        stack.push(first);
                    }
                })
                .unwrap();
            }
            Some(PageType::Overflow) => {
                let next = node::overflow(&g).unwrap().0;
                if next != node::NONE {
                    stack.push(next);
                }
            }
            other => panic!("page {p} of tree {} is {other:?}", t.id()),
        }
    }
    out
}

/// Puts keys `range` (4 bytes big-endian) into `t`, or deletes them, in
/// transactions of 10 000 writes.
fn write_range(e: &Engine, t: Tree, range: std::ops::Range<u32>, delete: bool) {
    let keys: Vec<u32> = range.collect();
    for chunk in keys.chunks(10_000) {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        for i in chunk {
            if delete {
                tx.delete(t, &i.to_be_bytes()).unwrap();
            } else {
                tx.put(t, &i.to_be_bytes(), b"v").unwrap();
            }
        }
        tx.commit().unwrap();
    }
}

/// rmp #80 AC 1 and 5 (TS-14 Garbage tree, design D6). After a crash that
/// leaves 100 000 delete-stamped entries, open reads no page of their
/// tree, measured with the pool's page-read counter and its resident set,
/// with the collector paused from the start; a pass then drains every one
/// through the garbage tree in chunks, and no chunk holds more than
/// [`crate::tx::gc::CHUNK`] entries or charges more than one chunk's bytes:
/// GC memory is one chunk, whatever the garbage. The integrity check,
/// garbage completeness included, passes before and after. Runs on
/// persistent storage when `LPG_LAB_EXT4` is set.
#[test]
fn after_a_crash_open_reads_no_tree_and_a_pass_drains_100k_delete_stamps() {
    const N: u32 = 100_000;
    for d in crate::test_support::test_dirs() {
        let f = crash_fault(d.path());
        let (t, pages);
        {
            let e = create_on(d.path(), &f);
            pause_gc(&e);
            t = tree(&e);
            write_range(&e, t, 0..N, false);
            write_range(&e, t, 0..N, true);
            assert_eq!(garbage_entries(&e).len(), N as usize);
            // The pages reach the data file and the redo point passes the
            // deletes, so recovery reads none of them.
            e.checkpoint().unwrap();
            pages = tree_pages(&e, t);
            drop(e);
        }
        f.crash(Crash::DropAll).unwrap();
        let e = open_paused(d.path(), &f);
        assert!(!e.recovered().clean);
        let fetches = e.pool().fetches();
        let resident = pages
            .iter()
            .filter(|&&p| e.pool().resident(p).is_some())
            .count();
        eprintln!(
            "open: {fetches} page reads in all; {resident} of the {} pages of the tree resident",
            pages.len()
        );
        assert_eq!(resident, 0, "open read pages of the tree");
        assert!(
            fetches < pages.len() as u64,
            "open read {fetches} pages, the tree has {}",
            pages.len()
        );
        check(&e);
        let p = gc(&e);
        assert_eq!(p.removed, N as usize);
        assert!(raw(&e, t).is_empty());
        assert!(garbage_entries(&e).is_empty());
        let trace = e.core().mvcc.gc_trace();
        let entry = 16 + 4 + crate::tx::gc::ENTRY_OVERHEAD;
        assert_eq!(trace.chunk_entries, crate::tx::gc::CHUNK);
        assert_eq!(trace.chunk_bytes, crate::tx::gc::CHUNK as u64 * entry);
        eprintln!(
            "chunk peak: {} entries, {} bytes, for {N} garbage entries",
            trace.chunk_entries, trace.chunk_bytes
        );
        drop(trace);
        check(&e);
        e.close().unwrap();
    }
}

/// rmp #80 AC 2 (TS-09 Members, TS-14 Crash): a garbage-collection batch
/// lost with its WAL group is redone. The writer fails from the close of
/// the group the pass's batches join (`crash_after(0)` in its
/// `before_close` point), so none of them is durable; after the crash the
/// targets, the dropped tree and their garbage entries are all back, the
/// integrity check passes, and a pass does the work again. Runs on
/// persistent storage when `LPG_LAB_EXT4` is set.
#[test]
fn a_collector_batch_lost_with_its_group_is_redone() {
    for d in crate::test_support::test_dirs() {
        let f = crash_fault(d.path());
        let (t, gone);
        {
            let e = create_on(d.path(), &f);
            pause_gc(&e);
            t = tree(&e);
            gone = tree(&e);
            commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
            commit_puts(&e, gone, &[(b"x", b"1")]);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            tx.delete(t, b"a").unwrap();
            tx.delete(t, b"c").unwrap();
            tx.drop_tree(gone).unwrap();
            tx.commit().unwrap();
            assert_eq!(garbage_entries(&e).len(), 3);
            let f2 = f.clone();
            *e.wal().points.before_close.lock().unwrap() = Some(Box::new(move || {
                f2.crash_after(0);
            }));
            // The chunk's batch applies before the writer closes its group;
            // a free step after the crash point may fail.
            if let Ok(p) = pass(e.core()) {
                assert_eq!(p.removed, 2);
                assert!(e.wal().wait_durable(p.group.unwrap()).is_err());
            }
            drop(e);
        }
        f.crash(Crash::DropAll).unwrap();
        let e = open_paused(d.path(), &f);
        let stamped: Vec<Vec<u8>> = raw(&e, t)
            .into_iter()
            .filter(|(_, _, s)| s.deleted != 0)
            .map(|(k, _, _)| k)
            .collect();
        assert_eq!(stamped, vec![b"a".to_vec(), b"c".to_vec()]);
        assert!(e.store().tree_status(gone.id()).unwrap().is_some());
        assert_eq!(garbage_entries(&e).len(), 3);
        check(&e);
        let p = gc(&e);
        assert_eq!((p.removed, p.trees), (2, 1));
        assert_eq!(raw(&e, t).len(), 1);
        assert!(garbage_entries(&e).is_empty());
        check(&e);
        e.close().unwrap();
    }
}

/// Entries in strictly increasing key order for a bulk build: `n` keys,
/// 8 bytes big-endian, each with a value of 2 049 bytes, one byte over the
/// inline limit, so each value takes one overflow page.
struct Big {
    i: u64,
    n: u64,
    key: [u8; 8],
    value: Vec<u8>,
}

impl crate::storage::btree::bulk::SortedEntries for Big {
    fn next_entry(&mut self) -> crate::storage::error::Result<Option<(&[u8], &[u8])>> {
        if self.i == self.n {
            return Ok(None);
        }
        self.key = self.i.to_be_bytes();
        self.i += 1;
        Ok(Some((&self.key, &self.value)))
    }
}

/// The pages of tree `id` in the integrity check's report.
fn reported_pages(e: &Engine, id: u64) -> u64 {
    let r = e.store().check().unwrap();
    assert!(r.is_ok(), "{:?}", r.problems);
    let s = r.trees.iter().find(|s| s.id == id).unwrap();
    s.leaves + s.inner + s.overflow
}

/// rmp #80 AC 3 (TS-14 Freeing a dropped tree, design D6): a dropped tree
/// of more than 100 000 pages, with delete-stamped entries, is freed in
/// internal batches of at most 1 024 pages. The pass is stopped after 40
/// batches, as a crash between two batches stops it (`GcTrace`), and the
/// process crashes; after the reopen the walk resumes from the cursor in
/// the drop marker. The integrity check passes with the tree half freed
/// (page membership: no page leaks or is in two places) and after the
/// free, and the pages freed by both runs add up to the tree's pages, each
/// listed once. Runs on persistent storage when `LPG_LAB_EXT4` is set.
#[test]
fn a_dropped_tree_of_100k_pages_is_freed_in_batches_and_resumes_after_a_crash() {
    const STOP: usize = 40;
    for d in crate::test_support::test_dirs() {
        let f = crash_fault(d.path());
        let (t, pages, free_before, first);
        {
            let e = create_on(d.path(), &f);
            pause_gc(&e);
            t = e
                .bulk_build(&mut Big {
                    i: 0,
                    n: 100_000,
                    key: [0; 8],
                    value: vec![7u8; 2049],
                })
                .unwrap();
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for i in (0..100_000u64).step_by(1000) {
                tx.delete(t, &i.to_be_bytes()).unwrap();
            }
            tx.commit().unwrap();
            pages = reported_pages(&e, t.id());
            assert!(pages > 100_000, "{pages} pages");
            free_before = free_pages(&e).len() as u64;
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            tx.drop_tree(t).unwrap();
            tx.commit().unwrap();
            assert_eq!(garbage_entries(&e).len(), 101);
            e.core().mvcc.gc_trace().stop_after_steps = STOP;
            assert!(matches!(pass(e.core()), Err(Error::MemoryLimit { .. })));
            first = e.core().mvcc.gc_trace().free_steps.clone();
            assert_eq!(first.len(), STOP);
            let (_, _, cursor) = e.store().tree_drop_state(t.id()).unwrap().unwrap();
            assert!(cursor.is_some(), "the drop marker holds the walk cursor");
            // Dropping the engine makes every joined group durable.
            drop(e);
        }
        f.crash(Crash::DropAll).unwrap();
        let e = open_paused(d.path(), &f);
        assert!(!e.recovered().clean);
        check(&e);
        let p = gc(&e);
        assert_eq!(p.trees, 1);
        let second = e.core().mvcc.gc_trace().free_steps.clone();
        let steps: Vec<u64> = first.iter().chain(&second).copied().collect();
        assert!(
            steps.iter().all(|&n| n <= 1024),
            "a batch freed more than 1 024 pages: {steps:?}"
        );
        // The 100 delete-stamped entries, older than the drop, went first,
        // each with its one overflow page, in the batch of their chunk.
        assert_eq!(steps.iter().sum::<u64>() + 100, pages);
        assert!(steps.len() as u64 >= (pages - 100).div_ceil(1024));
        eprintln!(
            "{} of the {pages} pages freed in {} batches ({} before the crash), largest {}",
            steps.iter().sum::<u64>(),
            steps.len(),
            first.len(),
            steps.iter().max().unwrap()
        );
        assert_eq!(e.store().tree_status(t.id()).unwrap(), None);
        assert_eq!(free_pages(&e).len() as u64, free_before + pages);
        assert!(garbage_entries(&e).is_empty());
        check(&e);
        assert_free_list_distinct(&e);
        e.close().unwrap();
    }
}

/// The free walk with small budgets (TS-14 Freeing a dropped tree): a
/// dropped tree of three levels, with overflow values and delete-stamped
/// entries, freed one internal batch at a time with budgets of 1, 3, 7
/// and 50 pages. After every batch the integrity check passes, the
/// partly freed tree included, every batch keeps its budget once past its
/// first leaf, and the batches free each page of the tree once.
#[test]
fn free_steps_with_small_budgets_free_every_page_once() {
    for budget in [1u64, 3, 7, 50] {
        let (_d, e) = db();
        pause_gc(&e);
        let t = tree(&e);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for i in 0..3000u32 {
            let v: &[u8] = if i % 100 == 0 {
                &[5u8; 9000]
            } else {
                &[5u8; 40]
            };
            tx.put(t, &i.to_be_bytes(), v).unwrap();
        }
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for i in (0..3000u32).step_by(7) {
            tx.delete(t, &i.to_be_bytes()).unwrap();
        }
        tx.commit().unwrap();
        let pages = reported_pages(&e, t.id());
        let free = free_pages(&e).len() as u64;
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.drop_tree(t).unwrap();
        let dropped = tx.commit().unwrap().unwrap();
        let store = e.store();
        let (mut freed, mut steps) = (0u64, 0u32);
        loop {
            let (_, _, cursor) = store.tree_drop_state(t.id()).unwrap().unwrap();
            let mut st = store.lock();
            let (done, n) = store
                .free_dropped_step(&mut st, None, t, dropped, cursor.as_deref(), budget)
                .unwrap();
            drop(st);
            freed += n;
            steps += 1;
            check(&e);
            if done {
                break;
            }
        }
        assert_eq!(freed, pages, "budget {budget}");
        assert!(steps > 1, "budget {budget}: one step");
        assert_eq!(store.tree_status(t.id()).unwrap(), None);
        assert_eq!(free_pages(&e).len() as u64, free + pages);
        assert!(garbage_entries(&e).is_empty());
        assert_free_list_distinct(&e);
    }
}

lpg_test! {
    /// rmp #80 AC 4 (TS-12 garbage completeness): randomized workloads over
    /// several trees, puts inline and in overflow chains, deletes, puts over
    /// deleted keys, tree drops and creations, snapshot readers held across
    /// rounds and passes at random points. After every round the integrity
    /// check, which counts garbage entries against delete-stamped entries and
    /// dropped trees, passes; at the end, with no reader left, a pass empties
    /// the garbage tree. Seeded by the test's seed (TS-30).
    fn the_garbage_tree_stays_complete_under_randomized_workloads(ctx) {
        use rand::RngExt;
        let seed = ctx.seed_text();
        let mut rng = ctx.stream("workload");
        let (_d, e) = db();
        pause_gc(&e);
        let mut trees: Vec<Tree> = (0..3).map(|_| tree(&e)).collect();
        let mut readers: Vec<Transaction> = Vec::new();
        for round in 0..40 {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            for _ in 0..rng.random_range(1..60) {
                let t = trees[rng.random_range(0..trees.len())];
                let k = rng.random_range(0u32..200).to_be_bytes();
                match rng.random_range(0..10) {
                    0..=4 => {
                        let v = if rng.random_range(0..10) == 0 {
                            vec![3u8; 3000]
                        } else {
                            vec![3u8; rng.random_range(0..50)]
                        };
                        tx.put(t, &k, &v).unwrap();
                    }
                    _ => {
                        tx.delete(t, &k).unwrap();
                    }
                }
            }
            if rng.random_range(0..8) == 0 && trees.len() > 1 {
                let i = rng.random_range(0..trees.len());
                tx.drop_tree(trees.remove(i)).unwrap();
            }
            tx.commit().unwrap();
            if rng.random_range(0..6) == 0 {
                trees.push(tree(&e));
            }
            match rng.random_range(0..4) {
                0 => readers.push(e.begin(Isolation::Snapshot).unwrap()),
                1 if !readers.is_empty() => {
                    let i = rng.random_range(0..readers.len());
                    readers.remove(i).commit().unwrap();
                }
                _ => {}
            }
            if rng.random_range(0..3) == 0 {
                gc(&e);
            }
            let r = e.store().check().unwrap();
            assert!(r.is_ok(), "seed {seed} round {round}: {:?}", r.problems);
        }
        for r in readers {
            r.commit().unwrap();
        }
        gc(&e);
        assert!(garbage_entries(&e).is_empty(), "seed {seed}");
        check(&e);
    }
}

/// TS-14 Dropped trees: the entries a commit delete-stamps in a tree it
/// also drops sort after the tree's own garbage entry. Here they span
/// three chunks and the tree takes three free steps; the pass is stopped
/// after the first step. The next pass finds the tree being freed, leaves
/// its remaining entries to the free walk, which removes their garbage
/// entries with their leaves, and the integrity check passes in between
/// (delete-stamped entries in the unfreed part keep their garbage
/// entries) and after; every page of the tree is freed once.
#[test]
fn entries_of_a_tree_being_freed_go_with_its_leaves() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = tree(&e);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for i in 0..3000u32 {
        tx.put(t, &i.to_be_bytes(), &[4u8; 2049]).unwrap();
    }
    tx.commit().unwrap();
    let pages = reported_pages(&e, t.id());
    let free = free_pages(&e).len() as u64;
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for i in 0..3000u32 {
        tx.delete(t, &i.to_be_bytes()).unwrap();
    }
    tx.drop_tree(t).unwrap();
    tx.commit().unwrap();
    assert_eq!(garbage_entries(&e).len(), 3001);
    let garbage_tree = crate::catalog::GARBAGE_TREE;
    let garbage_pages = reported_pages(&e, garbage_tree);
    e.core().mvcc.gc_trace().stop_after_steps = 1;
    assert!(matches!(pass(e.core()), Err(Error::MemoryLimit { .. })));
    let (_, _, cursor) = e.store().tree_drop_state(t.id()).unwrap().unwrap();
    assert!(cursor.is_some());
    // The first chunk's batch removed 1 023 entries, each with its page;
    // the first step took the garbage entries of the leaves it freed.
    let left = garbage_entries(&e).len();
    assert!(left > 1 && left <= 3001 - 1023, "{left}");
    check(&e);
    e.core().mvcc.gc_trace().stop_after_steps = 0;
    let p = gc(&e);
    assert_eq!((p.trees, p.removed), (1, 0));
    assert_eq!(e.store().tree_status(t.id()).unwrap(), None);
    assert!(garbage_entries(&e).is_empty());
    // The garbage tree's emptied leaves are freed too.
    let shrunk = garbage_pages - reported_pages(&e, garbage_tree);
    assert_eq!(free_pages(&e).len() as u64, free + pages + shrunk);
    check(&e);
    assert_free_list_distinct(&e);
}

/// The count of the versions the oldest snapshot keeps ends when the
/// collector is asked to stop: `close` waits for the collector's thread
/// (rmp #426).
#[test]
fn the_count_of_kept_versions_ends_when_the_collector_stops() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = tree(&e);
    write_range(&e, t, 0..3_000, false);
    let old = e.begin(Isolation::Snapshot).unwrap();
    write_range(&e, t, 0..3_000, true);
    let ends = || {
        let mut counted = None;
        crate::tx::gc::report_snapshots(e.core(), Duration::ZERO, &mut counted);
        counted.is_some()
    };
    assert!(
        ends(),
        "precondition: a snapshot is behind, and the count ends"
    );
    e.core().mvcc.stop_gc();
    assert!(!ends(), "the count went on to its end");
    old.abort();
}

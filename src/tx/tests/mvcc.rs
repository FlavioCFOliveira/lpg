//! MVCC (TS-14, rmp #27): snapshots, private write sets, old versions as
//! in-tree version entries (TS-06, rmp #77), memory caps.

use super::*;
use crate::storage::error::Error;
use crate::sync::{Mutex, mpsc};

/// While a commit is paused after its apply step, under the commit latch
/// (TS-16 between steps 6 and 7), a reader whose snapshot is older reads
/// none of its changes, and so does a reader that begins during the pause,
/// since nothing is published yet; once the commit returns, a new
/// transaction reads all of them (FR-TX-001, FR-TX-006).
#[test]
fn a_paused_commit_is_invisible_until_published_then_wholly_visible() {
    let (_d, e) = db();
    let t = tree(&e);
    let keys: Vec<String> = (0..40).map(|i| format!("k{i:02}")).collect();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            tx.put(t, k.as_bytes(), b"old").unwrap();
        }
        tx.commit().unwrap();
    }
    let mut early = e.begin(Isolation::Serializable).unwrap();
    let before = all(&mut early, t);
    assert_eq!(before.len(), 40);
    let (paused_tx, paused) = mpsc::channel::<()>();
    let (go, go_rx) = mpsc::channel::<()>();
    let (paused_tx, go_rx) = (Mutex::new(paused_tx), Mutex::new(go_rx));
    *e.wal().points.after_apply.lock().unwrap() = Some(Box::new(move || {
        paused_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().unwrap();
    }));
    std::thread::scope(|s| {
        let w = s.spawn(|| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for (i, k) in keys.iter().enumerate() {
                match i % 4 {
                    0 => {
                        tx.delete(t, k.as_bytes()).unwrap();
                    }
                    _ => tx.put(t, k.as_bytes(), b"new value").unwrap(),
                }
            }
            tx.put(t, b"z-created", b"new").unwrap();
            tx.commit().unwrap().unwrap()
        });
        paused.recv().unwrap();
        // The commit is applied to the pages but not published. What the
        // readers see is collected first and asserted after the commit is
        // released, so a failure cannot leave it paused.
        let scanned = all(&mut early, t);
        let points: Vec<Option<Vec<u8>>> = before
            .iter()
            .map(|(k, _)| early.get(t, k).unwrap())
            .collect();
        let created = early.get(t, b"z-created").unwrap();
        let mut during = e.begin(Isolation::Snapshot).unwrap();
        let during_snapshot = during.snapshot();
        let during_scan = all(&mut during, t);
        drop(during);
        go.send(()).unwrap();
        let ts = w.join().unwrap();
        assert_eq!(scanned, before);
        let want: Vec<Option<Vec<u8>>> = before.iter().map(|(_, v)| Some(v.clone())).collect();
        assert_eq!(points, want);
        assert_eq!(created, None);
        assert_eq!(during_snapshot, early.snapshot());
        assert_eq!(during_scan, before);
        assert_eq!(ts, early.snapshot() + 1);
    });
    *e.wal().points.after_apply.lock().unwrap() = None;
    // The early snapshot still reads the old state, from old versions.
    assert_eq!(all(&mut early, t), before);
    early.commit().unwrap();
    let mut late = e.begin(Isolation::Serializable).unwrap();
    let after = all(&mut late, t);
    let mut want: Vec<(Vec<u8>, Vec<u8>)> = keys
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 4 != 0)
        .map(|(_, k)| (k.as_bytes().to_vec(), b"new value".to_vec()))
        .collect();
    want.push((b"z-created".to_vec(), b"new".to_vec()));
    assert_eq!(after, want);
}

/// A key updated by three commits, read at four snapshots (one before
/// each commit and one after the last), returns each version exactly once,
/// by point read and by scan.
#[test]
fn a_key_updated_three_times_reads_each_version_at_its_snapshot() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    let mut snaps = vec![e.begin(Isolation::Snapshot).unwrap()];
    for v in [b"v1", b"v2", b"v3"] {
        commit_puts(&e, t, &[(b"k", v)]);
        snaps.push(e.begin(Isolation::Snapshot).unwrap());
    }
    let seen: Vec<Option<Vec<u8>>> = snaps
        .iter_mut()
        .map(|tx| tx.get(t, b"k").unwrap())
        .collect();
    assert_eq!(
        seen,
        vec![
            None,
            Some(b"v1".to_vec()),
            Some(b"v2".to_vec()),
            Some(b"v3".to_vec())
        ]
    );
    for (tx, want) in snaps.iter_mut().zip(&seen) {
        let scanned: Vec<Vec<u8>> = all(tx, t).into_iter().map(|(_, v)| v).collect();
        assert_eq!(scanned, want.iter().cloned().collect::<Vec<_>>());
    }
    // Two replaced versions are kept, on disk, for the older snapshots.
    assert_eq!(version_entries(&e), 2);
}

/// A transaction reads its own writes; no other transaction does; an abort
/// leaves no trace: no page change, no old version, no lock, no memory.
#[test]
fn own_writes_are_private_and_an_abort_leaves_no_trace() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
    pause_gc(&e);
    let pages = raw(&e, t);
    let used = e.accountant().used();
    let mut w = e.begin(Isolation::Serializable).unwrap();
    w.put(t, b"a", b"10").unwrap();
    w.put(t, b"c", b"30").unwrap();
    assert!(w.delete(t, b"b").unwrap());
    assert_eq!(w.get(t, b"a").unwrap(), Some(b"10".to_vec()));
    assert_eq!(w.get(t, b"b").unwrap(), None);
    assert_eq!(all(&mut w, t), kv(&[("a", "10"), ("c", "30")]));
    let mut other = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(all(&mut other, t), kv(&[("a", "1"), ("b", "2")]));
    other.commit().unwrap();
    assert!(e.accountant().used() > used, "the write set is charged");
    w.abort();
    assert_eq!(raw(&e, t), pages);
    assert_eq!(version_entries(&e), 0);
    assert!(e.core().mvcc.locks.is_empty());
    assert_eq!(e.accountant().used(), used);
    let mut after = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(all(&mut after, t), kv(&[("a", "1"), ("b", "2")]));
}

/// A transaction that wrote nothing commits without drawing a commit
/// timestamp: nothing is published or logged (TS-16 step 1, FR-TX-010).
#[test]
fn a_read_only_transaction_draws_no_commit_timestamp() {
    let (_d, e) = db();
    let t = tree(&e);
    let ts = commit_puts(&e, t, &[(b"a", b"1")]);
    let end = e.store().lock().log_ref().group.end();
    let mut r = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(r.get(t, b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(r.commit().unwrap(), None);
    let st = e.store().lock();
    assert_eq!(st.log_ref().counters.commit_ts, ts);
    assert_eq!(st.log_ref().group.end(), end);
    drop(st);
    assert_eq!(e.wal().published(), ts);
    assert_eq!(commit_puts(&e, t, &[(b"a", b"2")]), ts + 1);
}

/// The bytes the memory accountant holds outside the buffer pool's page
/// buffers: what a write could charge for an old version.
fn outside_cache(e: &Engine) -> u64 {
    let pool = e.pool();
    let buffers = pool.buffer_frames().max(pool.floor_frames());
    e.accountant().used() - buffers * crate::storage::page::PAGE_SIZE as u64
}

/// FR-LIM-005 (rmp #77): a long reader keeps old versions while a writer
/// replaces large values, until the old versions take more than the
/// memory cap. They are version entries on disk (TS-06): no operation
/// fails, the accountant holds no byte for them (what it holds outside
/// the cache is the same after every round), its peak stays within the
/// cap, and the reader reads its whole snapshot. Until rmp #77 the writer
/// failed with `MemoryLimit` once the old versions filled the cap.
#[test]
fn old_versions_beyond_the_cap_fail_nothing_and_charge_no_memory() {
    const SMALL: u64 = 8 << 20;
    let (_d, e) = db_with_cap(SMALL);
    let t = tree(&e);
    pause_gc(&e);
    let big = vec![7u8; 20_000];
    let keys: Vec<Vec<u8>> = (0..40u32).map(|i| i.to_be_bytes().to_vec()).collect();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            tx.put(t, k, &big).unwrap();
        }
        tx.commit().unwrap();
    }
    let mut reader = e.begin(Isolation::Snapshot).unwrap();
    let snapshot = all(&mut reader, t);
    let mut held = None;
    let mut replaced = 0u64;
    let mut round = 0u8;
    while replaced <= SMALL + SMALL / 4 {
        round += 1;
        let v = vec![round; 20_000];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            tx.put(t, k, &v).unwrap();
        }
        tx.commit().unwrap();
        replaced += (keys.len() * big.len()) as u64;
        // The write keys of the commit, which no serializable snapshot
        // needs, are freed; the version entries stay for the reader.
        crate::tx::gc::pass(e.core()).unwrap();
        let now = outside_cache(&e);
        assert_eq!(*held.get_or_insert(now), now, "round {round}");
    }
    assert_eq!(version_entries(&e), keys.len() * usize::from(round));
    assert!(
        e.accountant().peak() <= SMALL,
        "peak {}",
        e.accountant().peak()
    );
    assert_eq!(all(&mut reader, t), snapshot);
    for (k, v) in &snapshot {
        assert_eq!(reader.get(t, k).unwrap().as_ref(), Some(v));
    }
    reader.commit().unwrap();
    e.check().unwrap();
}

/// FR-LIM-007: a transaction whose writes exceed the cap succeeds: its
/// write set spills to private files (rmp #87); the accountant never
/// passes the cap; when it ends without committing, nothing it wrote is
/// visible, its memory is returned and its files are removed. Until rmp
/// #87 the transaction failed at the write that did not fit.
#[test]
fn a_transaction_beyond_the_cap_spills_and_an_abort_changes_nothing() {
    const SMALL: u64 = 8 << 20;
    let (d, e) = db_with_cap(SMALL);
    let t = tree(&e);
    commit_puts(&e, t, &[(b"keep", b"1")]);
    let used = e.accountant().used();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let v = vec![1u8; 100_000];
    for i in 0..200u32 {
        tx.put(t, &i.to_be_bytes(), &v).unwrap();
    }
    assert!(tx.writes.spilled(), "20 MB of writes under an 8 MiB cap");
    assert_eq!(tx.get(t, &7u32.to_be_bytes()).unwrap(), Some(v.clone()));
    drop(tx);
    assert!(e.accountant().used() <= used);
    assert!(e.accountant().peak() <= SMALL);
    assert_eq!(
        std::fs::read_dir(d.path().join(crate::storage::spill::TMP))
            .map(|r| r.count())
            .unwrap_or(0),
        0
    );
    let mut r = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(all(&mut r, t), kv(&[("keep", "1")]));
}

/// A page-copy failure in step 6 (the `FailCopy` arm of the fault suite)
/// is undone: no entry carries the commit's stamp, no old version is left,
/// the write keys are withdrawn, and the next commit takes the same
/// timestamp (TS-16 step 6 undo).
#[test]
fn a_failed_page_copy_leaves_no_stamp_and_no_old_version() {
    let (_d, e) = db();
    let t = tree(&e);
    let ts = commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2")]);
    pause_gc(&e);
    let pages = raw(&e, t);
    let sets = e.core().mvcc.committed.len();
    // The small path's failure is reported, not retried on the large path.
    e.core()
        .no_large_retry
        .store(true, crate::sync::atomic::Ordering::Relaxed);
    let pool = e.pool();
    let n = pool.copy_calls.load(crate::sync::atomic::Ordering::SeqCst);
    pool.fail_copy
        .store(n + 1, crate::sync::atomic::Ordering::SeqCst);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.put(t, b"a", b"10").unwrap();
    tx.delete(t, b"b").unwrap();
    tx.put(t, b"c", b"3").unwrap();
    let err = tx.commit().unwrap_err();
    assert!(matches!(err, Error::MemoryLimit { .. }), "{err:?}");
    assert_eq!(raw(&e, t), pages);
    assert!(
        raw(&e, t)
            .iter()
            .all(|(_, _, s)| s.created <= ts && s.deleted == 0)
    );
    assert_eq!(version_entries(&e), 0);
    assert_eq!(e.core().mvcc.committed.len(), sets);
    assert!(e.core().mvcc.locks.is_empty());
    e.check().unwrap();
    assert_eq!(commit_puts(&e, t, &[(b"a", b"11")]), ts + 1);
    assert_eq!(read(&e, t, b"a"), Some(b"11".to_vec()));
}

/// After a drop without close, reopen shows exactly the committed entries,
/// stamped; the old version that existed when the engine was dropped is a
/// version entry no snapshot can read any more (TS-06, rmp #77).
#[test]
fn reopen_after_a_drop_shows_the_committed_stamped_entries_and_no_old_version() {
    let d = graph_dir();
    let t;
    let (t1, t2, t3);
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
        t1 = commit_puts(&e, t, &[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
        let mut old = e.begin(Isolation::Snapshot).unwrap();
        t2 = commit_puts(&e, t, &[(b"a", b"10")]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.delete(t, b"b").unwrap();
        t3 = tx.commit().unwrap().unwrap();
        assert_eq!(old.get(t, b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(version_entries(&e), 1);
        // An uncommitted transaction is lost with the drop.
        let mut lost = e.begin(Isolation::Serializable).unwrap();
        lost.put(t, b"d", b"4").unwrap();
        drop(lost);
        drop(old);
    }
    let e = reopen(d.path());
    assert!(!e.recovered().clean);
    // The version entry is logged page content, so it may survive the
    // drop; no snapshot can read it any more: its delete stamp is at or
    // below the recovered commit timestamp.
    let ts = e.core().wal.published();
    assert!(
        raw(&e, t)
            .iter()
            .all(|(_, _, s)| !s.version || (s.deleted != 0 && s.deleted <= ts))
    );
    let mut r = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(all(&mut r, t), kv(&[("a", "10"), ("c", "3")]));
    r.commit().unwrap();
    // The entries carry their stamps (`b` until garbage collection removes
    // it); a created stamp may have been frozen by a later rewrite.
    let stamps: Vec<(Vec<u8>, Stamps)> = raw(&e, t)
        .into_iter()
        .filter(|(k, _, s)| k.as_slice() != b"b" && !s.version)
        .map(|(k, _, s)| (k, s))
        .collect();
    assert_eq!(stamps.len(), 2);
    for (k, s) in stamps {
        let want = if k == b"a" { t2 } else { t1 };
        assert!(s.created == want || s.created == 0, "{k:?} {s:?}");
        assert_eq!(s.deleted, 0);
    }
    assert!(t3 > t2);
    e.close().unwrap();
}

/// The value of update `i` of [`n_updates_read_their_version_at_every_snapshot`]:
/// in an overflow chain for even `i`, inline for odd `i`.
fn update_value(i: usize) -> Vec<u8> {
    if i.is_multiple_of(2) {
        vec![i as u8; 5000]
    } else {
        format!("v{i}").into_bytes()
    }
}

/// rmp #77, TS-06 Version entries: a key updated by six commits, its value
/// alternately in an overflow chain and inline, read at seven snapshots,
/// one before each commit and one after the last. Each snapshot reads its
/// value by point read, by a scan of the whole tree, whose neighbours on
/// both sides show that the version entries are grouped under their key,
/// and by a scan that starts inside the key's versions (a chunk resumes
/// at `key ‖ 0`). The five old versions are version entries of the tree,
/// each owning the chain of its value (the integrity check's membership).
#[test]
fn n_updates_read_their_version_at_every_snapshot() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    commit_puts(&e, t, &[(b"a", b"A"), (b"z", b"Z")]);
    let mut snaps = vec![(e.begin(Isolation::Snapshot).unwrap(), None)];
    for i in 0..6 {
        commit_puts(&e, t, &[(b"k", &update_value(i))]);
        snaps.push((e.begin(Isolation::Snapshot).unwrap(), Some(update_value(i))));
    }
    assert_eq!(version_entries(&e), 5);
    for (tx, want) in &mut snaps {
        assert_eq!(&tx.get(t, b"k").unwrap(), want);
        let mut scan = vec![(b"a".to_vec(), b"A".to_vec())];
        scan.extend(want.iter().map(|v| (b"k".to_vec(), v.clone())));
        scan.push((b"z".to_vec(), b"Z".to_vec()));
        assert_eq!(all(tx, t), scan);
        let mut after = Vec::new();
        tx.scan_range(t, b"k\0", None, |k, v| {
            after.push((k.to_vec(), v.to_vec()));
            true
        })
        .unwrap();
        assert_eq!(after, vec![(b"z".to_vec(), b"Z".to_vec())]);
    }
    for (tx, _) in snaps {
        tx.commit().unwrap();
    }
    e.check().unwrap();
}

/// rmp #77: a put over a delete-stamped entry keeps the replaced entry as
/// a version entry with its own delete stamp, so a snapshot between the
/// delete and the put reads the key as absent, an older one reads the
/// value before the delete, and a newer one the new value.
#[test]
fn a_put_over_a_deleted_entry_keeps_its_delete_stamp_in_the_version_entry() {
    let (_d, e) = db();
    let t = tree(&e);
    pause_gc(&e);
    let created = commit_puts(&e, t, &[(b"k", b"v1")]);
    let mut before = e.begin(Isolation::Snapshot).unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.delete(t, b"k").unwrap());
    let deleted = tx.commit().unwrap().unwrap();
    let mut between = e.begin(Isolation::Snapshot).unwrap();
    let put = commit_puts(&e, t, &[(b"k", b"v3")]);
    let mut after = e.begin(Isolation::Snapshot).unwrap();
    assert_eq!(before.get(t, b"k").unwrap(), Some(b"v1".to_vec()));
    assert_eq!(all(&mut before, t), kv(&[("k", "v1")]));
    assert_eq!(between.get(t, b"k").unwrap(), None);
    assert_eq!(all(&mut between, t), Vec::new());
    assert_eq!(after.get(t, b"k").unwrap(), Some(b"v3".to_vec()));
    let versions: Vec<(Vec<u8>, Stamps)> = raw(&e, t)
        .into_iter()
        .filter(|(_, _, s)| s.version)
        .map(|(k, _, s)| (k, s))
        .collect();
    let mut key = b"k".to_vec();
    key.extend_from_slice(&(u64::MAX - put).to_be_bytes());
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].0, key);
    assert_eq!(versions[0].1.deleted, deleted);
    assert!(versions[0].1.created == created || versions[0].1.created == 0);
    for tx in [before, between, after] {
        tx.commit().unwrap();
    }
    e.check().unwrap();
}

/// What the hook of
/// [`a_reader_between_the_version_insert_and_the_overwrite_reads_the_old_value`]
/// saw: the point read and the scan of the old snapshot, the current
/// entry's value, and whether a version entry of the key existed.
type Seen = (Option<Vec<u8>>, Vec<(Vec<u8>, Vec<u8>)>, Vec<u8>, bool);

/// rmp #77, TS-06 apply order: a commit that updates a key is stopped
/// between its two page changes, after it has inserted the version entry
/// and before it overwrites the current entry (`Trees::after_version`,
/// with the commit latch held). There, and again after the commit, a
/// reader whose snapshot is older reads the old value by point read and by
/// scan, never "absent", for a value inline and one in an overflow chain.
/// At the stop the current entry still holds the old value and the version
/// entry exists, so the stop is between the two changes.
#[test]
fn a_reader_between_the_version_insert_and_the_overwrite_reads_the_old_value() {
    for old in [b"old".to_vec(), vec![3u8; 6000]] {
        let (_d, e) = db();
        let t = tree(&e);
        pause_gc(&e);
        commit_puts(&e, t, &[(b"a", b"A"), (b"k", &old), (b"z", b"Z")]);
        let mut reader = e.begin(Isolation::Snapshot).unwrap();
        let s = reader.snapshot();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
        let out = Arc::clone(&seen);
        *e.store().trees.after_version.lock().unwrap() = Some(Box::new(move |store, tree, key| {
            let mut v = Vec::new();
            let point = store.get_visible(tree, key, s, &mut v).unwrap().map(|_| v);
            let mut scan = Vec::new();
            store
                .scan_range_visible(tree, b"", None, s, |k, v, _| {
                    scan.push((k.to_vec(), v.to_vec()));
                    true
                })
                .unwrap();
            let mut current = Vec::new();
            store.get_stamped(tree, key, &mut current).unwrap();
            let mut version = false;
            store
                .scan_prefix_all(tree, key, |_, _, st| {
                    version |= st.version;
                    true
                })
                .unwrap();
            out.lock().unwrap().push((point, scan, current, version));
        }));
        commit_puts(&e, t, &[(b"k", b"new")]);
        *e.store().trees.after_version.lock().unwrap() = None;
        let want = vec![
            (b"a".to_vec(), b"A".to_vec()),
            (b"k".to_vec(), old.clone()),
            (b"z".to_vec(), b"Z".to_vec()),
        ];
        let seen = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(
            seen,
            vec![(Some(old.clone()), want.clone(), old.clone(), true)]
        );
        assert_eq!(reader.get(t, b"k").unwrap(), Some(old.clone()));
        assert_eq!(all(&mut reader, t), want);
        reader.commit().unwrap();
        assert_eq!(read(&e, t, b"k"), Some(b"new".to_vec()));
    }
}

/// rmp #77, TS-16 step 6 undo: a batch that fails after it has inserted a
/// version entry (the third page copy of the batch fails, after the first
/// leaf, which receives the version entry of a value in an overflow chain,
/// and the garbage-tree leaf, which receives its garbage entry (rmp #80),
/// have changed) is undone with its pages: no version entry is left, every
/// entry and value is as before, the old chain belongs to the current
/// entry again (the integrity check's membership), and the next commit
/// succeeds.
#[test]
fn an_undone_batch_leaves_no_version_entry() {
    let (_d, e) = db();
    let t = tree(&e);
    let big = vec![9u8; 6000];
    let keys: Vec<Vec<u8>> = (0..600u32)
        .map(|i| format!("k{i:04}").into_bytes())
        .collect();
    {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for k in &keys {
            let v: &[u8] = if k == &keys[0] { &big } else { &[b'x'; 40] };
            tx.put(t, k, v).unwrap();
        }
        tx.commit().unwrap();
    }
    pause_gc(&e);
    let pages = raw(&e, t);
    let kept = Arc::new(crate::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&kept);
    *e.store().trees.after_version.lock().unwrap() = Some(Box::new(move |_, _, _| {
        count.fetch_add(1, crate::sync::atomic::Ordering::SeqCst);
    }));
    e.core()
        .no_large_retry
        .store(true, crate::sync::atomic::Ordering::Relaxed);
    let pool = e.pool();
    let n = pool.copy_calls.load(crate::sync::atomic::Ordering::SeqCst);
    pool.fail_copy
        .store(n + 3, crate::sync::atomic::Ordering::SeqCst);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.put(t, &keys[0], b"small now").unwrap();
    tx.put(t, &keys[599], b"changed").unwrap();
    let err = tx.commit().unwrap_err();
    *e.store().trees.after_version.lock().unwrap() = None;
    assert!(matches!(err, Error::MemoryLimit { .. }), "{err:?}");
    assert!(kept.load(crate::sync::atomic::Ordering::SeqCst) >= 1);
    assert_eq!(raw(&e, t), pages);
    assert_eq!(version_entries(&e), 0);
    e.check().unwrap();
    assert_eq!(read(&e, t, &keys[0]), Some(big));
    commit_puts(&e, t, &[(&keys[0], b"small now")]);
    assert_eq!(version_entries(&e), 1);
    e.check().unwrap();
}

/// The value of key `i` in round `round` of
/// [`a_crash_with_live_readers_leaves_only_garbage_version_entries`]: in an
/// overflow chain for even `i`, inline for odd `i`.
fn crash_value(i: u32, round: u8) -> Vec<u8> {
    if i.is_multiple_of(2) {
        vec![round; 3000]
    } else {
        vec![round; 30]
    }
}

/// The storage of a crash run in `dir`: [`crate::storage::FsStorage`] on
/// persistent storage; in `/tmp/lpgram`, a `tmpfs` where `fsync` reaches
/// no disk, the test storage that skips it.
fn crash_storage(dir: &std::path::Path) -> Arc<dyn crate::storage::Storage> {
    if dir.starts_with(crate::test_support::GRAPH_DIR) {
        crate::test_support::no_flush()
    } else {
        Arc::new(crate::storage::FsStorage)
    }
}

/// rmp #77, TS-13: a process killed with live readers that hold old
/// versions. The child commits values inline and in overflow chains,
/// opens a snapshot reader after each commit, replaces every value four
/// times, prints the last commit timestamp once it is durable, then waits,
/// holding its readers, until the parent kills it (SIGKILL). After the
/// reopen, before garbage collection runs (its thread starts paused,
/// `gc::PAUSED_AT_START`), every version entry the child wrote is still
/// there and is garbage: deleted at or below the recovered commit
/// timestamp, so no new snapshot can read it. A new snapshot reads the
/// last values, and the integrity check passes, garbage completeness
/// included (TS-12). A pass then removes every version entry, found
/// through the garbage tree (rmp #80).
/// Runs on persistent storage, ext4 and XFS, when `LPG_LAB_EXT4` and
/// `LPG_LAB_XFS` are set ([`crate::test_support::test_dirs`]), else in
/// `/tmp/lpgram`.
#[test]
fn a_crash_with_live_readers_leaves_only_garbage_version_entries() {
    use crate::test_support::child;
    use std::io::BufRead as _;
    const DIR: &str = "LPG_VERSION_CRASH_DIR";
    const KEYS: u32 = 20;
    const ROUNDS: u8 = 4;
    if child::role().is_some() {
        let dir = std::path::PathBuf::from(std::env::var_os(DIR).unwrap());
        let e = Engine::create_tuned(
            &dir,
            crash_storage(&dir),
            CAP,
            crate::test_support::OWNER,
            Arc::new(RecordingSink::default()),
            tuning(),
        )
        .unwrap();
        let t = tree(&e);
        let mut readers = Vec::new();
        let mut last = 0;
        for round in 0..=ROUNDS {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for i in 0..KEYS {
                tx.put(t, &i.to_be_bytes(), &crash_value(i, round)).unwrap();
            }
            last = tx.commit().unwrap().unwrap();
            readers.push(e.begin(Isolation::Snapshot).unwrap());
        }
        println!("TREE {} {} LAST {last}", t.id(), t.root());
        loop {
            std::thread::park();
        }
    }
    let test = child::test_path(
        module_path!(),
        "a_crash_with_live_readers_leaves_only_garbage_version_entries",
    );
    for d in crate::test_support::test_dirs() {
        let mut c = child::spawn(&test, "crash", &[(DIR, d.path().as_os_str())]);
        let stdout = c.child.stdout.take().unwrap();
        let line = std::io::BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
            // libtest prints the test's name on the same line first.
            .find_map(|l| l.find("TREE ").map(|i| l[i..].to_owned()));
        let stderr = c.kill();
        let line = line.unwrap_or_else(|| panic!("the child printed no tree: {stderr}"));
        let f: Vec<u64> = line
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        let (t, last) = (Tree::new(f[0], f[1]), f[2]);
        crate::tx::gc::PAUSED_AT_START
            .lock()
            .unwrap()
            .push(d.path().to_path_buf());
        let e = Engine::open_tuned(
            d.path(),
            crash_storage(d.path()),
            CAP,
            Arc::new(RecordingSink::default()),
            tuning(),
        );
        let e = e.unwrap();
        assert!(!e.recovered().clean);
        let ts = e.core().wal.published();
        assert!(ts >= last, "recovered {ts}, printed {last}");
        let versions: Vec<Stamps> = raw(&e, t)
            .into_iter()
            .filter(|(_, _, s)| s.version)
            .map(|(_, _, s)| s)
            .collect();
        assert_eq!(versions.len(), (KEYS * u32::from(ROUNDS)) as usize);
        assert!(versions.iter().all(|s| s.deleted != 0 && s.deleted <= ts));
        let mut r = e.begin(Isolation::Snapshot).unwrap();
        for i in 0..KEYS {
            assert_eq!(
                r.get(t, &i.to_be_bytes()).unwrap(),
                Some(crash_value(i, ROUNDS))
            );
        }
        assert_eq!(all(&mut r, t).len(), KEYS as usize);
        r.commit().unwrap();
        e.check().unwrap();
        let problems = e.store().check().unwrap().problems;
        assert!(problems.is_empty(), "{problems:?}");
        pause_gc(&e);
        let p = crate::tx::gc::pass(e.core()).unwrap();
        assert!(p.removed >= versions.len(), "{p:?}");
        assert_eq!(version_entries(&e), 0);
        crate::tx::gc::PAUSED_AT_START
            .lock()
            .unwrap()
            .retain(|p| p != d.path());
        e.check().unwrap();
        e.close().unwrap();
    }
}

//! Read sets of transactions that can never write (FR-TX-010, rmp #243)
//! and the in-place prefix read of one leaf (rmp #243): results against a
//! model at every snapshot, the reads they record, and the writes a
//! transaction without a read set refuses.

use std::collections::BTreeMap;

use rand::RngExt;

use super::*;
use crate::storage::error::Error;
use crate::test_support::lpg_test;
use crate::tx::conflict::Interval;

/// A reader and the model of what it sees.
type Reader = (Transaction, BTreeMap<Vec<u8>, Vec<u8>>);

/// The key of member `i` of group `g`: the group is the 2-byte prefix.
fn key(g: u16, i: u16) -> Vec<u8> {
    [g.to_be_bytes(), i.to_be_bytes()].concat()
}

/// The keys of `m` with prefix `p`.
fn expect(m: &BTreeMap<Vec<u8>, Vec<u8>>, p: &[u8]) -> Vec<Vec<u8>> {
    m.keys().filter(|k| k.starts_with(p)).cloned().collect()
}

/// The keys `tx` reads in place under prefix `p`, `None` when the read
/// needs a cursor.
fn in_leaf(tx: &mut Transaction, t: Tree, p: &[u8], limit: usize) -> Option<Vec<Vec<u8>>> {
    let hi = Interval::prefix(p).hi;
    let mut out = Vec::new();
    let done = tx
        .scan_prefix_in_leaf(t, p, hi.as_deref(), limit, |k| out.push(k.to_vec()))
        .unwrap();
    done.then_some(out)
}

lpg_test! {
    /// rmp #243: snapshots opened between seeded commits of puts,
    /// replacing puts (version entries, TS-06) and deletes over groups of
    /// 0 to 1 200 keys read every group in place exactly as the snapshot
    /// sees it, or decline (a group that spans leaves); a declined or
    /// accepted read counts the entries a cursor counts (PROFILE, rmp #45).
    fn an_in_leaf_prefix_read_returns_each_snapshot_or_declines(ctx) {
        let (_d, e) = db();
        pause_gc(&e);
        let t = tree(&e);
        let mut rng = ctx.stream("workload");
        const GROUPS: u16 = 40;
        let size = |g: u16| if g % 10 == 9 { 1200 } else { (g * 7) % 60 };
        let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let mut readers: Vec<Reader> = Vec::new();
        for round in 0..6 {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for g in 0..GROUPS {
                for i in 0..size(g) {
                    if round > 0 && !rng.random_ratio(1, 3) {
                        continue;
                    }
                    let k = key(g, i);
                    if round > 0 && rng.random_ratio(1, 3) {
                        tx.delete(t, &k).unwrap();
                        model.remove(&k);
                    } else {
                        let v = vec![rng.random::<u8>(); rng.random_range(1..60)];
                        tx.put(t, &k, &v).unwrap();
                        model.insert(k, v);
                    }
                }
            }
            tx.commit().unwrap();
            let iso = if round % 2 == 0 { Isolation::Serializable } else { Isolation::Snapshot };
            readers.push((e.begin(iso).unwrap(), model.clone()));
        }
        let (mut accepted, mut declined) = (0, 0);
        for (mut tx, m) in readers {
            // The first use of the tree reads its directory entry (TS-15),
            // which no read below must count.
            tx.get(t, b"").unwrap();
            for g in 0..GROUPS + 2 {
                let p = g.to_be_bytes();
                let before = tx.entries_read;
                let got = in_leaf(&mut tx, t, &p, usize::MAX);
                let probe = tx.entries_read - before;
                let before = tx.entries_read;
                let mut cursor = Vec::new();
                tx.scan_prefix(t, &p, |k, _| {
                    cursor.push(k.to_vec());
                    true
                })
                .unwrap();
                let scanned = tx.entries_read - before;
                assert_eq!(cursor, expect(&m, &p), "group {g} through a cursor");
                match got {
                    Some(keys) => {
                        accepted += 1;
                        assert_eq!(keys, cursor, "group {g} in place");
                        assert_eq!(probe, scanned, "group {g}: entries counted");
                    }
                    None => {
                        declined += 1;
                        assert_eq!(probe, 0, "group {g}: a declined read counts nothing");
                    }
                }
            }
            tx.abort();
        }
        assert!(accepted > 0 && declined > 0, "{accepted} accepted, {declined} declined");
    }
}

/// rmp #243: the in-place read declines a tree the transaction wrote, and
/// a prefix with as many keys as its limit or more; it accepts an empty
/// prefix.
#[test]
fn an_in_leaf_prefix_read_declines_own_writes_and_a_full_limit() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(&key(1, 0), b"a"), (&key(1, 1), b"b")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(
        in_leaf(&mut tx, t, &1u16.to_be_bytes(), 3).unwrap().len(),
        2
    );
    // A chunk of exactly `limit` entries is a cursor's: it reports a resume
    // key.
    assert_eq!(in_leaf(&mut tx, t, &1u16.to_be_bytes(), 2), None);
    assert_eq!(
        in_leaf(&mut tx, t, &2u16.to_be_bytes(), 0),
        Some(Vec::new())
    );
    tx.put(t, &key(3, 0), b"c").unwrap();
    assert_eq!(in_leaf(&mut tx, t, &1u16.to_be_bytes(), 9), None);
    tx.abort();
}

/// TS-15 Read sets, FR-TX-009: an in-place read records its prefix, so a
/// key a later commit inserts under it fails the reader's commit, while a
/// key outside it does not.
#[test]
fn an_in_leaf_prefix_read_records_its_prefix() {
    for (inserted, fails) in [(key(1, 5), true), (key(2, 0), false)] {
        let (_d, e) = db();
        let t = tree(&e);
        commit_puts(&e, t, &[(&key(1, 0), b"a"), (&key(9, 0), b"z")]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert_eq!(
            in_leaf(&mut tx, t, &1u16.to_be_bytes(), 9).unwrap().len(),
            1
        );
        tx.put(t, &key(9, 0), b"y").unwrap();
        commit_puts(&e, t, &[(&inserted, b"new")]);
        let r = tx.commit();
        assert_eq!(matches!(r, Err(Error::Serialization)), fails, "{r:?}");
    }
}

/// FR-TX-010, rmp #243: a serializable transaction whose read set is
/// skipped records none of its reads (point, range, in-place), commits
/// although a later commit changed what it read, and read only its
/// snapshot. Every write after the skip fails and aborts it, so no
/// validated commit can lack its read set.
#[test]
fn a_skipped_read_set_records_nothing_and_refuses_writes() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(&key(1, 0), b"1"), (&key(2, 0), b"1")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.skip_read_set());
    assert_eq!(tx.get(t, &key(1, 0)).unwrap(), Some(b"1".to_vec()));
    assert_eq!(all(&mut tx, t).len(), 2);
    assert_eq!(
        in_leaf(&mut tx, t, &2u16.to_be_bytes(), 9).unwrap().len(),
        1
    );
    assert!(tx.reads.all_intervals().is_empty());
    commit_puts(&e, t, &[(&key(1, 0), b"2"), (&key(1, 1), b"2")]);
    assert_eq!(tx.get(t, &key(1, 0)).unwrap(), Some(b"1".to_vec()));
    assert_eq!(tx.commit().unwrap(), None);

    type Write = fn(&mut Transaction, Tree) -> crate::storage::error::Result<()>;
    let writes: [Write; 4] = [
        |tx, t| tx.put(t, &key(5, 0), b"x"),
        |tx, t| tx.delete(t, &key(2, 0)).map(drop),
        |tx, t| tx.drop_tree(t),
        |tx, _| {
            tx.create_tree(crate::storage::btree::Keys::default())
                .map(drop)
        },
    ];
    for w in writes {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert!(tx.skip_read_set());
        let err = w(&mut tx, t).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");
        assert!(matches!(tx.get(t, &key(2, 0)), Err(Error::Aborted)));
    }
    assert_eq!(read(&e, t, &key(2, 0)), Some(b"1".to_vec()));
}

/// rmp #243: the read set is kept by a transaction that has written, and
/// under snapshot isolation there is none to skip.
#[test]
fn a_read_set_is_not_skipped_after_a_write_or_under_snapshot_isolation() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(&key(1, 0), b"1")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.put(t, &key(2, 0), b"2").unwrap();
    assert!(!tx.skip_read_set());
    tx.get(t, &key(1, 0)).unwrap();
    assert!(!tx.reads.all_intervals().is_empty());
    commit_puts(&e, t, &[(&key(1, 0), b"3")]);
    assert!(matches!(tx.commit(), Err(Error::Serialization)));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    assert!(!tx.skip_read_set());
    tx.abort();
}

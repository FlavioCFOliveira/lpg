//! Streaming transaction cursors (TS-14 Cursors, design D9, rmp #81):
//! results against a model at every snapshot, the read intervals they
//! record, the leaf they hold, and the page-reuse registration they renew
//! every 64 leaves.

use std::collections::BTreeMap;

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::storage::btree::Write;
use crate::storage::btree::scan::REREGISTER_LEAVES;
use crate::test_support::seed;
use crate::tx::cursor::ScanMode;

/// A reader and the model of what it sees.
type Reader = (Transaction, BTreeMap<Vec<u8>, Vec<u8>>);

fn key(i: u64) -> Vec<u8> {
    i.to_be_bytes().to_vec()
}

/// Every entry a cursor over `[lo, hi)` returns.
fn read(tx: &mut Transaction, t: Tree, lo: &[u8], hi: Option<&[u8]>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut c = tx.cursor(t, lo, hi, ScanMode::Normal).unwrap();
    let mut out = Vec::new();
    while let Some((k, v)) = c.next().unwrap() {
        out.push((k.to_vec(), v.to_vec()));
    }
    out
}

/// The entries of `m` in `[lo, hi)`.
fn expect(m: &BTreeMap<Vec<u8>, Vec<u8>>, lo: &[u8], hi: Option<&[u8]>) -> Vec<(Vec<u8>, Vec<u8>)> {
    m.range(lo.to_vec()..)
        .take_while(|(k, _)| hi.is_none_or(|h| k.as_slice() < h))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// TS-14 Cursors: snapshots opened between seeded commits of puts,
/// replacing puts (version entries, TS-06) and deletes over 2 000 keys,
/// some with overflow values, each read random ranges through cursors
/// that return exactly the snapshot's state with the reader's own puts and
/// deletes merged, in key order, across many leaves.
#[test]
fn cursors_return_each_snapshot_with_its_own_writes_merged() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = tree(&e);
    let mut rng = StdRng::seed_from_u64(seed());
    let value = |rng: &mut StdRng, i: u64| {
        let n = if rng.random_ratio(1, 50) {
            3000
        } else {
            rng.random_range(1..300)
        };
        let mut v = vec![(i % 251) as u8; n];
        v[0] = rng.random();
        v
    };
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut readers: Vec<Reader> = Vec::new();
    for round in 0..8 {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        for _ in 0..400 {
            let i = rng.random_range(0..2000u64);
            if rng.random_ratio(1, 4) {
                tx.delete(t, &key(i)).unwrap();
                model.remove(&key(i));
            } else {
                let v = value(&mut rng, i);
                tx.put(t, &key(i), &v).unwrap();
                model.insert(key(i), v);
            }
        }
        tx.commit().unwrap();
        if round % 2 == 1 {
            readers.push((e.begin(Isolation::Snapshot).unwrap(), model.clone()));
        }
    }
    let last = readers.len() - 1;
    for (r, (mut tx, mut m)) in readers.into_iter().enumerate() {
        // The reader's own writes, over the snapshot it reads. Only the
        // last reader, opened after the last commit, may write the keys
        // the commits wrote (TS-15 Write-write rule); the others write
        // keys above them.
        let first = if r == last { 0 } else { 2000 };
        for _ in 0..200 {
            let i = rng.random_range(first..2100u64);
            if rng.random_ratio(1, 3) {
                tx.delete(t, &key(i)).unwrap();
                m.remove(&key(i));
            } else {
                let v = value(&mut rng, i);
                tx.put(t, &key(i), &v).unwrap();
                m.insert(key(i), v);
            }
        }
        assert_eq!(read(&mut tx, t, b"", None), expect(&m, b"", None));
        for _ in 0..20 {
            let a = rng.random_range(0..2100u64);
            let b = a + rng.random_range(0..500u64);
            let (lo, hi) = (key(a), key(b));
            assert_eq!(
                read(&mut tx, t, &lo, Some(&hi)),
                expect(&m, &lo, Some(&hi)),
                "[{a}, {b})"
            );
        }
        tx.abort();
    }
}

/// TS-14 Cursors, TS-15 Read sets: a serializable cursor records exactly
/// what it returned. One stopped after ten keys does not conflict with a
/// later commit of a key above the tenth, and conflicts with one of a key
/// below it; one read to its end records its whole range, so a commit of
/// a new key above its last key, inside the range, fails it.
#[test]
fn a_cursor_records_what_it_returned_as_its_read() {
    let (_d, e) = db();
    let t = tree(&e);
    let kv: Vec<(Vec<u8>, Vec<u8>)> = (0..100u64).map(|i| (key(i * 2), vec![1])).collect();
    let pairs: Vec<(&[u8], &[u8])> = kv.iter().map(|(k, v)| (&k[..], &v[..])).collect();
    commit_puts(&e, t, &pairs);
    let other = tree(&e);
    // `write` commits a key of `t` after the reader read `n` entries of
    // `[0, 1000)`, `None` for all of them; returns the reader's result.
    let run = |n: Option<usize>, write: u64| {
        let mut r = e.begin(Isolation::Serializable).unwrap();
        {
            let mut c = r
                .cursor(t, &key(0), Some(&key(1000)), ScanMode::Normal)
                .unwrap();
            let mut got = 0;
            while n.is_none_or(|n| got < n) && c.next().unwrap().is_some() {
                got += 1;
            }
        }
        commit_puts(&e, t, &[(&key(write)[..], &[2u8][..])]);
        r.put(other, b"x", b"y").unwrap();
        r.commit()
    };
    // Ten entries read: keys 0 to 18.
    assert!(run(Some(10), 101).is_ok(), "a key above the read");
    assert!(matches!(run(Some(10), 9), Err(Error::Serialization)));
    // Every entry read: the whole range, up to its bound.
    assert!(matches!(run(None, 999), Err(Error::Serialization)));
    assert!(run(None, 1001).is_ok(), "a key above the range");
}

/// TS-14 Cursors: a cursor holds one leaf copy whatever the range, and
/// reserves it: the bytes it holds reserved after 280 leaves are at most
/// twice those after one, at most a few pages, and the transaction counts
/// none of them once it ends.
#[test]
fn a_cursor_holds_and_reserves_one_leaf_whatever_the_range() {
    let (_d, e) = db();
    let t = tree(&e);
    let s = e.store();
    let keys: Vec<Vec<u8>> = (0..10_000u64).map(key).collect();
    for chunk in keys.chunks(1000) {
        let w: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree: t,
                key: k,
                value: Some(&[7u8; 200]),
                stamp: 0,
            })
            .collect();
        s.apply(&w).unwrap();
    }
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = tx.cursor(t, b"", None, ScanMode::Bulk).unwrap();
    c.next().unwrap().unwrap();
    let first = c.held();
    assert!(first > 0 && first <= 4 * 8192, "{first} bytes held");
    let mut n = 1;
    while c.next().unwrap().is_some() {
        n += 1;
    }
    assert_eq!(n, 10_000);
    assert!(c.held() <= 2 * first, "{} bytes after the scan", c.held());
    drop(c);
    assert_eq!(tx.operator_bytes.load(Ordering::Relaxed), 0);
    tx.abort();
}

/// TS-05 Reuse, TS-14 Cursors (m7): a long cursor registers for page reuse
/// again every 64 leaves. Pages freed after its first registration are not
/// reusable while it reads its first 64 leaves, and become reusable once
/// it has registered again, before it ends; it still returns every key
/// once, in order.
#[test]
fn a_long_cursor_registers_again_every_64_leaves() {
    let (_d, e) = db();
    pause_gc(&e);
    let t = tree(&e);
    let s = e.store();
    let put = |keys: &[Vec<u8>], value: Option<&[u8]>| {
        for chunk in keys.chunks(1000) {
            let w: Vec<Write<'_>> = chunk
                .iter()
                .map(|k| Write {
                    tree: t,
                    key: k,
                    value,
                    stamp: 0,
                })
                .collect();
            s.apply(&w).unwrap();
        }
    };
    // About 35 entries per leaf: more than 4 × 64 leaves in the range.
    let keys: Vec<Vec<u8>> = (0..12_000u64).map(key).collect();
    put(&keys, Some(&[7u8; 200]));
    let others: Vec<Vec<u8>> = (0..3000u64).map(|i| key(1_000_000 + i)).collect();
    put(&others, Some(&[8u8; 200]));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = tx
        .cursor(t, &key(0), Some(&key(12_000)), ScanMode::Bulk)
        .unwrap();
    let mut got = vec![c.next().unwrap().unwrap().0.to_vec()];
    assert_eq!(c.registrations(), 1);
    // Empty the leaves of the other keys: their pages are freed by a batch
    // that ends after the cursor registered.
    put(&others, None);
    let freed = s.lock().free_list().pages().count() as u64;
    assert!(freed >= 50, "{freed} pages freed");
    assert_eq!(s.lock().free_list().reusable(s.horizon()), 0);
    while c.registrations() < 2 {
        got.push(c.next().unwrap().expect("more keys").0.to_vec());
    }
    assert_eq!(
        s.lock().free_list().reusable(s.horizon()),
        freed,
        "the pages freed under the first registration are reusable"
    );
    assert!(got.len() < keys.len(), "before the cursor ends");
    while let Some((k, _)) = c.next().unwrap() {
        got.push(k.to_vec());
    }
    assert_eq!(got, keys);
    let leaves = s
        .check()
        .unwrap()
        .trees
        .iter()
        .find(|r| r.id == t.id())
        .map(|r| r.leaves)
        .unwrap();
    let per = u64::from(REREGISTER_LEAVES);
    assert!(leaves > 4 * per, "precondition: {leaves} leaves");
    // One registration per 64 leaves read.
    assert!(
        (leaves / per..=leaves / per + 1).contains(&c.registrations()),
        "{} registrations for {leaves} leaves",
        c.registrations()
    );
    drop(c);
    tx.abort();
    assert_eq!(
        s.horizon(),
        u64::MAX,
        "the cursor withdrew its registration"
    );
}

//! Reservations that the memory cap refuses while the read set holds the
//! memory (rmp #636; TS-15 Merging): a lock entry, a write key, the least
//! memory of a write set that spills, and a longer bound of an interval.

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::elle::run_ops;
use super::*;
use crate::storage::memory::Reservation;
use crate::test_support::history::{Event, History, Op, elle};
use crate::test_support::lpg_test;
use crate::tx::conflict::Interval;
use crate::tx::lock::Resource;

/// The points read before each reservation, two apart.
const POINTS: u64 = 4_000;

/// The reservation that is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Lock,
    WriteKey,
    Spill,
    Raise,
}

const PLACES: [Place; 4] = [Place::Lock, Place::WriteKey, Place::Spill, Place::Raise];

/// A key written before the reads.
const OWN: [u8; 1] = [0];
/// A key not written before.
const NEW: [u8; 1] = [1];

fn point(i: u64) -> [u8; 8] {
    (2 * i).to_be_bytes()
}

/// Takes all the memory but `bytes`, and what the pool gives down to its
/// floor.
fn leave(e: &Engine, bytes: u64) -> Vec<Reservation> {
    let free = || e.accountant().cap() - e.accountant().used();
    let mut held: Vec<Reservation> = e.pool().reserve(free()).into_iter().collect();
    while let Ok(r) = e.pool().reserve(crate::storage::page::PAGE_SIZE as u64) {
        held.push(r);
    }
    held.extend(e.pool().reserve(free()));
    held.sort_by_key(Reservation::bytes);
    held.last_mut().expect("some memory").shrink(bytes);
    assert_eq!(e.accountant().cap() - e.accountant().used(), bytes);
    held
}

/// Makes `tx` ask for the memory of `place`, with nothing free for it.
fn ask(e: &Engine, tx: &mut Transaction, t: Tree, place: Place) -> (Result<()>, Vec<Reservation>) {
    let lock = Resource::Key {
        tree: t.id(),
        key: NEW[..].into(),
    };
    let held = leave(
        e,
        if place == Place::WriteKey {
            lock.charge()
        } else {
            0
        },
    );
    let r = match place {
        Place::Lock | Place::WriteKey => tx.put(t, &NEW, b"new"),
        Place::Spill => tx.put(t, &OWN, &[7; 100 << 10]),
        // The next point after the last one read: its interval grows.
        Place::Raise => tx
            .get(t, &[&point(POINTS - 1)[..], &[0]].concat())
            .map(|_| ()),
    };
    (r, held)
}

/// A serializable transaction with a write and [`POINTS`] reads.
fn reader(e: &Engine, t: Tree) -> Transaction {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.put(t, &OWN, b"own").unwrap();
    for i in 0..POINTS {
        assert_eq!(tx.get(t, &point(i)).unwrap(), None);
    }
    tx
}

/// The intervals that `tx` holds, by tree.
fn intervals(tx: &Transaction, t: Tree) -> Vec<(u64, Interval)> {
    (0..=t.id())
        .flat_map(|id| {
            tx.reads
                .intervals(id)
                .iter()
                .map(move |iv| (id, iv.clone()))
        })
        .collect()
}

fn covers(wide: &Interval, iv: &Interval) -> bool {
    wide.lo <= iv.lo
        && match (&wide.hi, &iv.hi) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(w), Some(h)) => w >= h,
        }
}

/// The bytes that `tx` and `held` account for.
fn accounted(tx: &Transaction, held: &[Reservation]) -> u64 {
    tx.charge.as_ref().map_or(0, Reservation::bytes)
        + tx.reads.charged()
        + held.iter().map(Reservation::bytes).sum::<u64>()
}

/// At each place the refused reservation succeeds after a merge, every
/// interval read before stays covered, and a concurrent write of any point
/// read still refuses the commit.
#[test]
fn a_refused_reservation_merges_the_reads_and_keeps_their_conflicts() {
    for place in PLACES {
        // No conflict; the first, a middle and the last point; and, for the
        // place that reads one more key, that key.
        let mut writes = vec![None];
        writes.extend([0, POINTS / 2, POINTS - 1].map(|i| Some(point(i).to_vec())));
        if place == Place::Raise {
            writes.push(Some([&point(POINTS - 1)[..], &[0]].concat()));
        }
        for write in writes {
            let what = format!("{place:?}, a write of {write:?}");
            let (_d, e) = db_with_cap(32 << 20);
            let t = tree(&e);
            let mut tx = reader(&e, t);
            // What the open database and the registries hold.
            let others = e.accountant().guarded() - accounted(&tx, &[]);
            let before = intervals(&tx, t);
            assert!(before.len() as u64 >= POINTS, "{what}");
            let merges = MERGES.get();
            let (r, held) = ask(&e, &mut tx, t, place);
            r.unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(MERGES.get() > merges, "{what}: no merge");
            let after = intervals(&tx, t);
            assert!(after.len() < before.len(), "{what}");
            for (id, iv) in &before {
                assert!(
                    after.iter().any(|(i, wide)| i == id && covers(wide, iv)),
                    "{what}: {iv:?} of tree {id} is lost"
                );
            }
            assert_eq!(
                e.accountant().guarded(),
                others + accounted(&tx, &held),
                "{what}"
            );
            drop(held);
            let Some(key) = write else {
                tx.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
                continue;
            };
            let mut other = e.begin(Isolation::Snapshot).unwrap();
            other.put(t, &key, b"other").unwrap();
            other.commit().unwrap();
            let r = tx.commit();
            assert!(matches!(r, Err(Error::Serialization)), "{what}: {r:?}");
        }
    }
}

/// At each place, with every tree at one interval, the reservation fails with
/// `MemoryLimit` and ends the transaction: no lock, charge or write stays, and
/// another transaction writes the same keys at once.
#[test]
fn a_reservation_refused_after_the_merges_leaves_nothing_behind() {
    for place in PLACES {
        for roll_back in [true, false] {
            let (_d, e) = db_with_cap(32 << 20);
            let t = tree(&e);
            let mut tx = reader(&e, t);
            let others = e.accountant().guarded() - accounted(&tx, &[]);
            while tx.reads.merge_largest() {}
            let (r, held) = ask(&e, &mut tx, t, place);
            assert!(
                matches!(r, Err(Error::MemoryLimit { .. })),
                "{place:?}: {r:?}"
            );
            assert!(!tx.is_active(), "{place:?}");
            assert_eq!(e.core().mvcc.locks.held(tx.id), [], "{place:?}");
            assert_eq!(accounted(&tx, &[]), 0, "{place:?}");
            assert_eq!(
                e.accountant().guarded(),
                others + accounted(&tx, &held),
                "{place:?}"
            );
            drop(held);
            if roll_back {
                tx.abort();
            } else {
                let r = tx.commit();
                assert!(matches!(r, Err(Error::Aborted)), "{place:?}: {r:?}");
            }
            assert!(e.core().mvcc.locks.is_empty(), "{place:?}");
            let mut other = e.begin(Isolation::Serializable).unwrap();
            for key in [&OWN[..], &NEW] {
                assert_eq!(other.get(t, key).unwrap(), None, "{place:?}");
                other.put(t, key, b"other").unwrap();
            }
            other.abort();
        }
    }
}

/// A snapshot transaction keeps no read set, so a merge finds nothing.
#[test]
fn a_snapshot_transaction_has_no_reads_to_merge() {
    let (_d, e) = db_with_cap(32 << 20);
    let t = tree(&e);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    for i in 0..POINTS {
        assert_eq!(tx.get(t, &point(i)).unwrap(), None);
    }
    assert_eq!((intervals(&tx, t), tx.reads.charged()), (Vec::new(), 0));
    let (r, _held) = ask(&e, &mut tx, t, Place::Lock);
    assert!(matches!(r, Err(Error::MemoryLimit { .. })), "{r:?}");
}

lpg_test! {
    /// Eight threads whose reservations are refused at random, one in twenty,
    /// as a full cap refuses them, so that locks and write keys merge the
    /// reads made before: Elle finds the histories serializable.
    fn elle_finds_no_anomaly_when_refused_writes_merge_the_reads(ctx) {
        for list in [true, false] {
            let (_d, e) = db();
            let t = tree(&e);
            let refusals = ChaCha8Rng::seed_from_u64(ctx.rng().random());
            e.accountant().set_cranky(Some((0.05, refusals)));
            let h = History::default();
            let base: u64 = ctx.rng().random();
            let run = |th: usize| {
                let mut rng = ChaCha8Rng::seed_from_u64(base.wrapping_add(th as u64));
                let mut committed = 0;
                for i in 0..40 {
                    let mut ops: Vec<Op> = (0..rng.random_range(1..=4))
                        .map(|j| {
                            let key = rng.random_range(0..12);
                            let value = (th * 1_000_000 + i * 10 + j) as i64;
                            match (list, rng.random_range(0..2)) {
                                (true, 0) => Op::Append { key, value },
                                (true, _) => Op::ReadList { key, result: None },
                                (false, 0) => Op::Write { key, value },
                                (false, _) => Op::Read { key, result: None },
                            }
                        })
                        .collect();
                    let absent = rng.random_range(2..200);
                    h.record(Event::Invoke, th, ops.clone());
                    let ok = run_ops(&e, t, Isolation::Serializable, absent, &mut ops);
                    committed += u64::from(ok);
                    h.record(if ok { Event::Ok } else { Event::Fail }, th, ops);
                }
                (committed, MERGES.get())
            };
            let run = &run;
            let (committed, merges) = std::thread::scope(|s| {
                let threads: Vec<_> = (0..8).map(|th| s.spawn(move || run(th))).collect();
                threads
                    .into_iter()
                    .map(|t| t.join().unwrap())
                    .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
            });
            let model = if list { "list-append" } else { "rw-register" };
            println!("NOTE: {model}: {committed} of 320 committed, {merges} merges");
            assert!(merges > 0 && committed >= 32, "{model}: {merges} merges, {committed} committed");
            let v = elle(&format!("merged-{model}"), &h.to_edn(), model, "serializable");
            assert!(v.valid, "{}\n{}", v.path.display(), v.output);
        }
    }
}

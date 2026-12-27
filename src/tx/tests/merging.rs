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

/// Where an index scan asks for memory for the transaction's own writes
/// (rmp #641; `Transaction::index_scan_chunk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnPlace {
    /// The cursor over a write set that spilled.
    WriteSet,
    /// The keys that the changed elements give.
    Keys,
    /// The cursor over those keys, spilled, in a later chunk.
    KeysCursor,
}

const OWN_PLACES: [OwnPlace; 3] = [OwnPlace::WriteSet, OwnPlace::Keys, OwnPlace::KeysCursor];

/// Nodes that the transaction creates before the scan.
const CREATED: usize = 40;

/// The refused scan of `place`, on a database of its own: its result, what
/// it had to find, the transaction, and what the test holds. With
/// `merged`, each tree has one read interval before the scan.
fn own_scan(
    e: &Engine,
    t: Tree,
    place: OwnPlace,
    merged: bool,
) -> (Result<Vec<u64>>, Vec<u64>, Transaction, Vec<Reservation>) {
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::{Entity, SchemaKind};
    use crate::types::Value;

    let l = e.token(TokenKind::Label, "L").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    let index = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    e.wait_index(index).unwrap();
    // A quota that spills after a few entries.
    let spill = |on: bool| FORCED_WS_QUOTA.with(|q| q.set(on.then_some(1_000)));
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    spill(place == OwnPlace::WriteSet);
    let ids: Vec<u64> = (0..CREATED as i64)
        .map(|i| tx.create_node(&g, &[l], &[(p, Value::Int(i))]).unwrap())
        .collect();
    assert_eq!(tx.writes.spilled(), place == OwnPlace::WriteSet);
    // The scan reads the definition and the index, so that the refused one
    // records no new read; its keys are those of the first chunk.
    spill(place == OwnPlace::KeysCursor);
    let mut own = None;
    let first = tx.index_scan_chunk(&g, index, &[], None, usize::MAX, &mut own);
    assert_eq!(first.unwrap(), (ids.clone(), None));
    if place != OwnPlace::KeysCursor {
        own = None;
    }
    for i in 0..POINTS {
        assert_eq!(tx.get(t, &point(i)).unwrap(), None);
    }
    while merged && tx.reads.merge_largest() {}
    // Enough for the read of the definition, which merges the reads when it
    // is refused itself, and too little for each place.
    let held = leave(e, 2_000);
    let r = tx.index_scan_chunk(&g, index, &[], None, usize::MAX, &mut own);
    spill(false);
    (r.map(|(found, _)| found), ids, tx, held)
}

/// An index scan of a transaction that wrote merges the reads when the
/// memory for its own writes is refused: it returns the same elements, and a
/// concurrent write of a point read before still refuses the commit.
#[test]
fn an_index_scan_refused_the_memory_of_its_own_writes_merges_the_reads() {
    for place in OWN_PLACES {
        for write in [None, Some(0), Some(POINTS / 2), Some(POINTS - 1)] {
            let what = format!("{place:?}, a write of {write:?}");
            let (_d, e) = db_with_cap(32 << 20);
            let t = tree(&e);
            let (r, ids, tx, held) = own_scan(&e, t, place, false);
            assert_eq!(r.unwrap_or_else(|e| panic!("{what}: {e}")), ids, "{what}");
            assert!(
                (intervals(&tx, t).len() as u64) < POINTS,
                "{what}: no merge"
            );
            drop(held);
            if let Some(i) = write {
                let mut other = e.begin(Isolation::Snapshot).unwrap();
                other.put(t, &point(i), b"other").unwrap();
                other.commit().unwrap();
                let r = tx.commit();
                assert!(matches!(r, Err(Error::Serialization)), "{what}: {r:?}");
            } else {
                tx.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
            }
        }
    }
}

/// With every tree at one interval, the same scan fails with `MemoryLimit`
/// and ends the transaction: no lock or charge stays.
#[test]
fn an_index_scan_refused_after_the_merges_ends_the_transaction() {
    for place in OWN_PLACES {
        let (_d, e) = db_with_cap(32 << 20);
        let t = tree(&e);
        let (r, _, tx, _held) = own_scan(&e, t, place, true);
        assert!(
            matches!(r, Err(Error::MemoryLimit { .. })),
            "{place:?}: {r:?}"
        );
        assert!(!tx.is_active(), "{place:?}");
        assert_eq!(accounted(&tx, &[]), 0, "{place:?}");
        assert!(e.core().mvcc.locks.is_empty(), "{place:?}");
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

/// A transaction that created nodes and read [`POINTS`] points, with no
/// memory left. With `large`, its write set spilled, with values long enough
/// that a cursor over its runs needs more than the write set gives back.
fn commit_reader(e: &Engine, t: Tree, large: bool) -> (Transaction, Vec<Reservation>) {
    FORCED_WS_QUOTA.with(|q| q.set(large.then_some(1_000)));
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for k in 0..if large { 3 } else { 0 } {
        // Keys that no point equals.
        tx.put(t, &[0xFF, k], &[7; 40 << 10]).unwrap();
    }
    let g = tx.graph(crate::catalog::DEFAULT_GRAPH_ID).unwrap();
    for _ in 0..CREATED {
        tx.create_node(&g, &[], &[]).unwrap();
    }
    FORCED_WS_QUOTA.with(|q| q.set(None));
    for i in 0..POINTS {
        assert_eq!(tx.get(t, &point(i)).unwrap(), None);
    }
    assert_eq!(tx.writes.spilled(), large);
    (tx, leave(e, 0))
}

/// A commit that is refused memory merges the reads and tries again (rmp
/// #649), on the small path and at the first step of the large one. The
/// large path then needs more than the reads held, and fails as it did.
#[test]
fn a_commit_refused_memory_merges_the_reads() {
    for large in [false, true] {
        let (_d, e) = db_with_cap(32 << 20);
        let t = tree(&e);
        let (tx, held) = commit_reader(&e, t, large);
        let merges = MERGES.get();
        let r = tx.commit();
        assert!(MERGES.get() > merges, "large {large}: no merge");
        if large {
            assert!(matches!(r, Err(Error::MemoryLimit { .. })), "{r:?}");
        } else {
            assert!(matches!(r, Ok(Some(_))), "{r:?}");
        }
        drop(held);
        assert!(e.core().mvcc.locks.is_empty(), "large {large}");
        // The database stays usable.
        let mut after = e.begin(Isolation::Serializable).unwrap();
        after.put(t, &NEW, b"after").unwrap();
        after.commit().unwrap();
    }
}

/// A write of a point read that commits between the refusal and the second
/// attempt of a small commit refuses that attempt.
#[test]
fn a_conflict_between_the_attempts_of_a_commit_is_found() {
    for i in [0, POINTS / 2, POINTS - 1] {
        let (_d, e) = db_with_cap(32 << 20);
        let t = tree(&e);
        let (tx, held) = commit_reader(&e, t, false);
        // The hook runs once in each attempt that it is set for: the first
        // one sets it for the second.
        let hook = || &e.core().prelatch_hook;
        let set = |h| *hook().lock().unwrap() = Some(h);
        let merges = MERGES.get();
        let other = Engine::handle(e.core_arc());
        let again = Engine::handle(e.core_arc());
        set(Box::new(move || {
            assert_eq!(MERGES.get(), merges, "the first attempt");
            *again.core().prelatch_hook.lock().unwrap() = Some(Box::new(move || {
                assert!(MERGES.get() > merges, "the second attempt");
                drop(held);
                let mut w = other.begin(Isolation::Snapshot).unwrap();
                w.put(t, &point(i), b"other").unwrap();
                w.commit().unwrap();
            }));
        }));
        let r = tx.commit();
        assert!(hook().lock().unwrap().is_none(), "{i}: one attempt only");
        assert!(matches!(r, Err(Error::Serialization)), "{i}: {r:?}");
        let mut read = e.begin(Isolation::Serializable).unwrap();
        assert_eq!(
            read.get(t, &point(i)).unwrap().as_deref(),
            Some(&b"other"[..])
        );
        read.abort();
    }
}

//! Read sets, write keys and commit-time validation (TS-15 Read sets, Write
//! keys, Validation).
//!
//! A serializable transaction records each read as a half-open interval
//! `[lo, hi)` of encoded keys of one tree. Every `(tree, key)` a commit
//! writes is a write key; each read-write commit registers its write keys
//! under the commit latch with its commit timestamp. At commit, under the
//! latch and after drawing `commit_ts`, a serializable transaction's read
//! set is checked against the write keys of every commit with a timestamp
//! between its snapshot and its own: a write key inside a read interval of
//! the same tree fails the commit with [`Error::Serialization`]
//! (GQLSTATUS 25N11, FR-TX-008, FR-TX-009).
//!
//! The committed write-key sets stay exact up to Qw = cap / 32 bytes;
//! above it, the oldest sets are folded into at most eight summaries per
//! tree, inclusive key intervals with the highest commit timestamp folded
//! into them, which can add false conflicts and never hide one (TS-15
//! Summaries, design D3, rmp #76).
//!
//! fjall's optimistic transactions keep the same records, a single key, a
//! range or a whole keyspace per read and every written key as a conflict
//! key (R-FJALL @ `17ae672` `src/tx/optimistic/conflict_manager.rs:14-22,
//! 46-55`), and reject a commit whose reads overlap the conflict keys of a
//! transaction that committed after its snapshot (`oracle.rs:23-59`).
//! fjall has no memory cap and never merges reads; the merging rule below
//! is lpg's (TS-15 Merging).

use std::collections::{BTreeMap, VecDeque};

use crate::storage::error::{Error, Result};
use crate::storage::memory::Reservation;
use crate::sync::{Mutex, MutexGuard, PoisonError};

/// Bytes a write key or a summary is charged with beyond its key bytes.
const ENTRY_OVERHEAD: u64 = 48;

/// Bytes of one slot of a tree's interval list (`Vec<Interval>`). A list
/// is charged its capacity in slots, and grows by doubling (at least
/// [`FIRST_SLOTS`]) through [`ReadSet::add`], which reserves the new
/// buffer before allocating it and releases the old one after (rmp #136).
const SLOT: u64 = size_of::<Interval>() as u64;

/// The first capacity of a tree's interval list.
const FIRST_SLOTS: usize = 4;

/// Bytes charged once per tree of a read set for the map that holds the
/// trees (rmp #136): one `BTreeMap` node of the larger, internal kind (11
/// entries, 12 edges and a 16-byte header); the map holds at most one
/// node per entry.
const TREE_NODE: u64 =
    11 * size_of::<(u64, Vec<Interval>)>() as u64 + 12 * size_of::<usize>() as u64 + 16;

/// A half-open interval `[lo, hi)` of keys of one tree; `hi` `None` is
/// unbounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Interval {
    pub(crate) lo: Vec<u8>,
    pub(crate) hi: Option<Vec<u8>>,
}

impl Interval {
    /// The read of key `k`: `[k, k ‖ 0x00)`. `hi` is allocated at its
    /// exact length: copying `k` and then pushing would double its buffer.
    pub(crate) fn point(k: &[u8]) -> Interval {
        let mut hi = Vec::with_capacity(k.len() + 1);
        hi.extend_from_slice(k);
        hi.push(0);
        Interval {
            lo: k.to_vec(),
            hi: Some(hi),
        }
    }

    /// The read of every key with prefix `p`: `[p, p⁺)`, where `p⁺` is `p`
    /// with its last byte below 0xFF incremented and the bytes after it
    /// removed; unbounded if every byte of `p` is 0xFF (the empty prefix
    /// included: the whole tree).
    pub(crate) fn prefix(p: &[u8]) -> Interval {
        let hi = p.iter().rposition(|&b| b < 0xFF).map(|i| {
            let mut h = p[..=i].to_vec();
            h[i] += 1;
            h
        });
        Interval { lo: p.to_vec(), hi }
    }

    fn contains(&self, k: &[u8]) -> bool {
        self.lo.as_slice() <= k && self.hi.as_deref().is_none_or(|h| k < h)
    }

    /// Bytes charged for its key buffers: their capacity. Its slot is
    /// charged with its tree's list ([`SLOT`]).
    fn charge(&self) -> u64 {
        (self.lo.capacity() + self.hi.as_ref().map_or(0, Vec::capacity)) as u64
    }
}

/// The reads of one serializable transaction.
#[derive(Debug, Default)]
pub(crate) struct ReadSet {
    trees: BTreeMap<u64, Vec<Interval>>,
    charge: Option<Reservation>,
}

impl ReadSet {
    /// The intervals by tree (tests: a plan-cache hit records the reads of
    /// a compilation, rmp #220).
    #[cfg(test)]
    pub(crate) fn all_intervals(&self) -> &BTreeMap<u64, Vec<Interval>> {
        &self.trees
    }

    /// Records `iv` as a read of `tree`, reserving its bytes with
    /// `reserve` (the buffer pool's, which evicts before it refuses, TS-08):
    /// [`Interval::charge`]; when the tree's list is full, the doubled
    /// list's buffer, which exists beside the old one until the old one is
    /// freed; and [`TREE_NODE`] for the first interval of `tree`. An `iv`
    /// that starts where the tree's last interval ends widens that
    /// interval instead.
    /// When the reservation fails, the intervals of the tree with the most
    /// intervals are replaced by one interval from their lowest `lo` to
    /// their highest `hi`, and the reservation is tried again, tree by tree
    /// (TS-15 Merging). Merging only widens, so it can add false conflicts
    /// and never misses one.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if every tree holds one interval and the
    /// reservation still fails; other errors of `reserve`.
    pub(crate) fn add(
        &mut self,
        reserve: impl Fn(u64) -> Result<Reservation>,
        tree: u64,
        iv: Interval,
    ) -> Result<()> {
        // A read that starts where the tree's last one ends widens it: a
        // chunked scan resumes from the key after its last chunk, so its
        // chunks keep one interval (TS-14 Cursors).
        let contiguous = self
            .trees
            .get(&tree)
            .and_then(|v| v.last())
            .is_some_and(|last| last.hi.as_deref() == Some(iv.lo.as_slice()));
        if contiguous {
            return self.extend_last(reserve, tree, iv.hi.as_deref());
        }
        loop {
            // A merge below changes the list, so this is computed per try.
            let (new_tree, len, cap) = match self.trees.get(&tree) {
                Some(v) => (false, v.len(), v.capacity()),
                None => (true, 0, 0),
            };
            let grow_to = (len == cap).then(|| (2 * cap).max(FIRST_SLOTS));
            let bytes = iv.charge()
                + grow_to.map_or(0, |n| n as u64 * SLOT)
                + if new_tree { TREE_NODE } else { 0 };
            match reserve(bytes) {
                Ok(r) => {
                    match &mut self.charge {
                        Some(c) => c.absorb(r),
                        None => self.charge = Some(r),
                    }
                    let ivs = self.trees.entry(tree).or_default();
                    if let Some(n) = grow_to {
                        ivs.reserve_exact(n - len);
                        // `Vec` keeps the exact capacity asked of the
                        // global allocator.
                        debug_assert_eq!(ivs.capacity(), n);
                        if let Some(c) = &mut self.charge {
                            c.shrink(cap as u64 * SLOT);
                        }
                    }
                    ivs.push(iv);
                    return Ok(());
                }
                Err(Error::MemoryLimit { .. }) => {
                    if !self.merge_largest() {
                        return Err(Error::MemoryLimit { requested: bytes });
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Raises the upper bound of the last interval recorded for `tree` to
    /// `hi` (`None`: unbounded), if `hi` is above it, reserving the bytes
    /// it adds: a transaction cursor widens its one interval as it moves
    /// (TS-14 Cursors). A merge (above) may have replaced that interval by
    /// a wider one; raising it then only widens it further. A bound that
    /// fits the current buffer is copied into it; a longer one gets a new
    /// buffer of its exact length, reserved before it is allocated, since
    /// the old buffer lives until the new one replaces it.
    ///
    /// # Errors
    ///
    /// As [`ReadSet::add`]; [`Error::InvalidArgument`] if no interval of
    /// `tree` is recorded.
    pub(crate) fn extend_last(
        &mut self,
        reserve: impl Fn(u64) -> Result<Reservation>,
        tree: u64,
        hi: Option<&[u8]>,
    ) -> Result<()> {
        let Some(last) = self.trees.get_mut(&tree).and_then(|v| v.last_mut()) else {
            return Err(Error::InvalidArgument("no read interval to extend"));
        };
        let raise = match (&last.hi, hi) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(old), Some(new)) => new > old.as_slice(),
        };
        if !raise {
            return Ok(());
        }
        let before = last.hi.as_ref().map_or(0, Vec::capacity) as u64;
        match (&mut last.hi, hi) {
            (Some(h), Some(new)) if new.len() <= h.capacity() => {
                h.clear();
                h.extend_from_slice(new);
            }
            (h, None) => {
                *h = None;
                if let Some(c) = &mut self.charge {
                    c.shrink(before);
                }
            }
            (h, Some(new)) => {
                let r = match reserve(new.len() as u64) {
                    Ok(r) => r,
                    // The merge may have moved or raised the interval.
                    Err(Error::MemoryLimit { .. }) if self.merge_largest() => {
                        #[cfg(test)]
                        super::MERGES.with(|m| m.set(m.get() + 1));
                        return self.extend_last(reserve, tree, hi);
                    }
                    Err(e) => return Err(e),
                };
                match &mut self.charge {
                    Some(c) => c.absorb(r),
                    None => self.charge = Some(r),
                }
                *h = Some(new.to_vec());
                if let Some(c) = &mut self.charge {
                    c.shrink(before);
                }
            }
        }
        Ok(())
    }

    /// Merges the intervals of the tree with the most intervals into one,
    /// releasing the bytes saved. Returns `false` if every tree holds one.
    /// A transaction cursor whose reservation the pool refuses merges this
    /// way before it fails (TS-15 Merging, TS-14 Cursors).
    pub(crate) fn merge_largest(&mut self) -> bool {
        let Some((&tree, ivs)) = self
            .trees
            .iter()
            .filter(|(_, v)| v.len() > 1)
            .max_by_key(|(_, v)| v.len())
        else {
            return false;
        };
        let i_lo = (0..ivs.len()).min_by_key(|&i| &ivs[i].lo).expect("several");
        let i_hi = if ivs.iter().any(|i| i.hi.is_none()) {
            None
        } else {
            (0..ivs.len()).max_by_key(|&i| &ivs[i].hi)
        };
        let ivs = self.trees.get_mut(&tree).expect("found above");
        let before = ivs.iter().map(Interval::charge).sum::<u64>() + ivs.capacity() as u64 * SLOT;
        // The lowest `lo` and the highest `hi` are moved out, not copied,
        // and the old buffer is freed before the one-slot buffer is
        // allocated: the merge allocates nothing while the old list lives.
        let lo = std::mem::take(&mut ivs[i_lo].lo);
        let hi = i_hi.and_then(|i| ivs[i].hi.take());
        ivs.clear();
        ivs.shrink_to_fit();
        ivs.reserve_exact(1);
        ivs.push(Interval { lo, hi });
        let after = ivs[0].charge() + ivs.capacity() as u64 * SLOT;
        if let Some(c) = &mut self.charge {
            c.shrink(before.saturating_sub(after));
        }
        true
    }

    /// Whether any write key of `keys` lies in a read interval of its
    /// tree.
    pub(crate) fn overlaps(&self, keys: &WriteKeys) -> bool {
        keys.keys.iter().any(|(tree, k)| {
            self.trees
                .get(tree)
                .is_some_and(|ivs| ivs.iter().any(|iv| iv.contains(k)))
        })
    }

    /// Whether a read interval of `tree` overlaps the inclusive interval
    /// `[lo, hi]` of a summary.
    fn overlaps_range(&self, tree: u64, lo: &[u8], hi: &[u8]) -> bool {
        self.trees.get(&tree).is_some_and(|ivs| {
            ivs.iter()
                .any(|iv| iv.lo.as_slice() <= hi && iv.hi.as_deref().is_none_or(|h| lo < h))
        })
    }

    /// Intervals recorded, for tests.
    #[cfg(test)]
    pub(crate) fn intervals(&self, tree: u64) -> &[Interval] {
        self.trees.get(&tree).map_or(&[], Vec::as_slice)
    }

    /// Tests only: the bytes of the largest old list buffer that a
    /// doubling held beside its new one, charged during that doubling and
    /// released after it: half the largest list's capacity in slots.
    #[cfg(test)]
    pub(crate) fn last_growth(&self) -> u64 {
        self.trees
            .values()
            .map(|v| (v.capacity() / 2) as u64 * SLOT)
            .max()
            .unwrap_or(0)
    }

    /// Bytes reserved for the read set.
    pub(crate) fn charged(&self) -> u64 {
        self.charge.as_ref().map_or(0, Reservation::bytes)
    }
}

/// The write keys of one commit, sorted.
#[derive(Debug, Default)]
pub(crate) struct WriteKeys {
    keys: Vec<(u64, Box<[u8]>)>,
}

/// Frees the keys as [`WriteKeys::new`] allocated them (tests).
#[cfg(test)]
impl Drop for WriteKeys {
    fn drop(&mut self) {
        let keys = std::mem::take(&mut self.keys);
        crate::storage::memory::handed_off(|| drop(keys));
    }
}

impl WriteKeys {
    /// The write keys `keys`.
    pub(crate) fn new(mut keys: Vec<(u64, Box<[u8]>)>) -> WriteKeys {
        keys.sort();
        keys.dedup();
        // The set is freed by whichever thread collects it (`Committed`):
        // in the RAM-bound test it is copied into memory the thread
        // counter does not see ([`crate::storage::memory::handed_off`]).
        #[cfg(test)]
        if crate::storage::memory::UNCOUNTED_HANDOFFS.load(std::sync::atomic::Ordering::Relaxed) {
            let copy = crate::storage::memory::handed_off(|| {
                keys.iter().map(|(t, k)| (*t, k.clone())).collect()
            });
            return WriteKeys { keys: copy };
        }
        WriteKeys { keys }
    }

    /// The charge of the write key `key` (TS-14: reserved when the write
    /// enters the write set).
    pub(crate) fn charge_of(key: &[u8]) -> u64 {
        key.len() as u64 + ENTRY_OVERHEAD
    }

    /// Tests only: the charge of every key.
    #[cfg(test)]
    pub(crate) fn charge(&self) -> u64 {
        self.keys.iter().map(|(_, k)| WriteKeys::charge_of(k)).sum()
    }
}

/// The divisor of the memory cap that gives Qw, the bytes of exact
/// committed write-key sets (TS-08 Quotas; provisional, to be fixed by
/// measurement).
const QW_DIVISOR: u64 = 32;

/// Summaries kept per tree (TS-15 Summaries, K).
pub(crate) const SUMMARIES_PER_TREE: usize = 8;

#[cfg(test)]
thread_local! {
    /// Tests only: the Qw of every [`Committed`] created on this thread
    /// while it is set, in place of `cap / 32` ("Qw forced tiny", rmp #76).
    pub(crate) static FORCED_QW: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// A summary of folded write keys of one tree (TS-15 Summaries): the
/// inclusive interval `[lo, hi]` holds every key folded into it, and
/// `max_ts` is the highest commit timestamp folded into it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Summary {
    lo: Box<[u8]>,
    /// `None` when `hi` equals `lo`: a one-key summary holds its key once,
    /// so it is never charged more than that key's write key.
    hi: Option<Box<[u8]>>,
    max_ts: u64,
}

impl Summary {
    fn hi(&self) -> &[u8] {
        self.hi.as_deref().unwrap_or(&self.lo)
    }

    /// The summary of `keys`, the sorted, non-empty write keys of one tree
    /// of the commit at `ts`.
    fn of(keys: &[&[u8]], ts: u64) -> Summary {
        let (lo, hi) = (keys[0], keys[keys.len() - 1]);
        Summary {
            lo: lo.into(),
            hi: (hi != lo).then(|| hi.into()),
            max_ts: ts,
        }
    }

    /// The summary of every key of `self` and `other`.
    fn merge(&self, other: &Summary) -> Summary {
        let lo = self.lo.as_ref().min(other.lo.as_ref());
        let hi = self.hi().max(other.hi());
        Summary {
            lo: lo.into(),
            hi: (hi != lo).then(|| hi.into()),
            max_ts: self.max_ts.max(other.max_ts),
        }
    }

    /// Bytes charged: its key bytes and [`ENTRY_OVERHEAD`]. A new summary
    /// is charged at most the write keys it is made of, and a merge at
    /// most the two summaries it replaces, since its `lo` and `hi` are
    /// each a key of one of them.
    fn charge(&self) -> u64 {
        (self.lo.len() + self.hi.as_ref().map_or(0, |h| h.len())) as u64 + ENTRY_OVERHEAD
    }
}

/// The state of [`Committed`].
#[derive(Debug, Default)]
struct State {
    /// Exact write-key sets `(commit_ts, keys, charge)`, in commit order.
    exact: VecDeque<(u64, WriteKeys, Reservation)>,
    /// Bytes charged for `exact`: at most Qw after each registration.
    exact_bytes: u64,
    /// Summaries per tree, oldest first, at most [`SUMMARIES_PER_TREE`]
    /// each.
    summaries: BTreeMap<u64, VecDeque<Summary>>,
    /// Bytes charged for `summaries`, held by `summary_charge`.
    summary_bytes: u64,
    summary_charge: Option<Reservation>,
    /// The write-key sets of index builds' ONLINE commits, of the commits
    /// of POPULATING index definitions (TS-18 Online build), and the
    /// definition keys of dropped indexes (TS-15 Index drop),
    /// `(commit_ts, keys, charge)` in commit order: never folded, and
    /// checked by pre-latch validation only ([`Committed::validate_watch`]).
    switches: VecDeque<(u64, WriteKeys, Reservation)>,
}

impl State {
    /// Folds the write keys `keys` of the commit at `ts`, charged by
    /// `charge`, into summaries: each tree they touch gets one new summary
    /// from its lowest to its highest key; a tree that then has more than
    /// [`SUMMARIES_PER_TREE`] merges its two oldest. Of `charge`, only the
    /// bytes the summaries add stay reserved.
    fn fold(&mut self, ts: u64, keys: &WriteKeys, charge: Reservation) {
        // Sorted by tree, then key: each tree's keys are one run.
        let mut rest = keys.keys.as_slice();
        while let Some(&(tree, _)) = rest.first() {
            let n = rest.iter().take_while(|(t, _)| *t == tree).count();
            let run: Vec<&[u8]> = rest[..n].iter().map(|(_, k)| &**k).collect();
            rest = &rest[n..];
            let s = Summary::of(&run, ts);
            self.summary_bytes += s.charge();
            let list = self.summaries.entry(tree).or_default();
            list.push_back(s);
            if list.len() > SUMMARIES_PER_TREE {
                let a = list.pop_front().expect("more than K summaries");
                let b = list.pop_front().expect("more than K summaries");
                let m = a.merge(&b);
                self.summary_bytes = self.summary_bytes + m.charge() - a.charge() - b.charge();
                list.push_front(m);
            }
        }
        match &mut self.summary_charge {
            Some(c) => c.absorb(charge),
            None => self.summary_charge = Some(charge),
        }
        self.trim_summary_charge();
    }

    /// Releases the summary charge above `summary_bytes`.
    fn trim_summary_charge(&mut self) {
        if let Some(c) = &mut self.summary_charge {
            // The charges of the folded write keys cover the summaries made
            // of them (`Summary::charge`).
            debug_assert!(c.bytes() >= self.summary_bytes);
            c.shrink(c.bytes().saturating_sub(self.summary_bytes));
        }
    }
}

/// The write-key sets of committed read-write transactions (TS-14
/// Committed write-key sets): exact up to Qw = cap / 32 bytes, summarised
/// above it (TS-15 Summaries, design D3).
///
/// PostgreSQL's SSI likewise pushes its oldest committed serializable
/// transaction into summary form when its structures are full, and keeps on
/// each consolidated lock the latest commit sequence number of the
/// transactions that held it (R-PG @ `71e406c`
/// `src/backend/storage/lmgr/predicate.c:317-323, 1384-1430, 3677-3681,
/// 3743-3754`), to degrade "(mostly as false positive serialization
/// failure) gracefully in the face of memory pressure" (`:326-330`; Ports
/// and Grittner, PVLDB 5(12), 2012, §6 and §6.2). Unlike PostgreSQL, lpg
/// spills nothing to disk: its summaries are per-tree key intervals.
#[derive(Debug)]
#[cfg_attr(not(test), derive(Default))]
pub(crate) struct Committed {
    state: Mutex<State>,
    /// Tests only: Qw in place of `cap / 32` ([`FORCED_QW`]).
    #[cfg(test)]
    forced_qw: Option<u64>,
}

/// Tests only: a new [`Committed`] takes its Qw from [`FORCED_QW`].
#[cfg(test)]
impl Default for Committed {
    fn default() -> Committed {
        Committed {
            state: Mutex::default(),
            forced_qw: FORCED_QW.with(std::cell::Cell::get),
        }
    }
}

impl Committed {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Qw for the memory cap `cap` (TS-08 Quotas).
    fn qw(&self, cap: u64) -> u64 {
        #[cfg(test)]
        if let Some(q) = self.forced_qw {
            return q;
        }
        cap / QW_DIVISOR
    }

    /// Validates `reads`, of a transaction with snapshot `snapshot`,
    /// against the write keys of every commit above `snapshot` (TS-15
    /// Validation): the exact sets above `snapshot`, and every summary
    /// whose `max_ts` is above `snapshot` and whose interval overlaps a
    /// read interval of its tree. Called under the commit latch after
    /// `commit_ts` is drawn, so every earlier commit has registered its
    /// keys.
    ///
    /// # Errors
    ///
    /// [`Error::Serialization`] on an overlap.
    pub(crate) fn validate(&self, snapshot: u64, reads: &ReadSet) -> Result<()> {
        let st = self.state();
        let exact = || {
            st.exact
                .iter()
                .filter(|(ts, _, _)| *ts > snapshot)
                .any(|(_, keys, _)| reads.overlaps(keys))
        };
        let summarised = || {
            st.summaries.iter().any(|(tree, list)| {
                list.iter()
                    .any(|s| s.max_ts > snapshot && reads.overlaps_range(*tree, &s.lo, s.hi()))
            })
        };
        if exact() || summarised() {
            return Err(Error::Serialization);
        }
        Ok(())
    }

    /// [`Committed::validate`] for the reads `watch` of a pre-latch phase
    /// at read point `p` (TS-16 Pre-latch phase), which also checks the
    /// write keys of the ONLINE and index-definition commits above `p`
    /// ([`Committed::register_switch`]): a derivation that read an index
    /// POPULATING must run again under the latch once it is ONLINE, and one
    /// that ran before an index was defined must run again to write the
    /// index's side-tree records.
    ///
    /// # Errors
    ///
    /// [`Error::Serialization`] on an overlap.
    pub(crate) fn validate_watch(&self, p: u64, watch: &ReadSet) -> Result<()> {
        self.validate(p, watch)?;
        let switched = self
            .state()
            .switches
            .iter()
            .any(|(ts, keys, _)| *ts > p && watch.overlaps(keys));
        if switched {
            return Err(Error::Serialization);
        }
        Ok(())
    }

    /// Registers the write keys of an index build's ONLINE commit at
    /// `commit_ts`, charged by `charge` (TS-18 Online build, ONLINE commit;
    /// rmp #141): its definition's catalog key and its side tree's
    /// directory key; or those of the commit of a POPULATING index
    /// definition (TS-18 step 1; rmp #161): its catalog key and its two
    /// new trees' directory keys; or the catalog keys of the definitions an
    /// index drop deletes (rmp #169), whose dropped trees' directory keys
    /// are registered as usual, so a reader that used the index still
    /// fails. None of these changes any data: an index is another access
    /// path to the same committed elements, and a POPULATING one is used
    /// by no reader. So the serializable validation
    /// of read sets ([`Committed::validate`]) does not check these keys, as
    /// PostgreSQL's
    /// SSI takes no predicate lock on system catalogs
    /// (`PredicateLockingNeededForRelation`, R-PG @ `71e406c`
    /// `src/backend/storage/lmgr/predicate.c:466-475`), and
    /// `CREATE INDEX CONCURRENTLY` marks its index valid in `pg_index`
    /// (`src/backend/commands/indexcmds.c:1864`, `index_set_state_flags`,
    /// `src/backend/catalog/index.c:3617-3625`) after waiting for older
    /// snapshots instead of failing them (`indexcmds.c:1853`). The
    /// pre-latch validation checks them ([`Committed::validate_watch`]): a
    /// derivation that wrote a change to the side tree, or that ran before
    /// the definition existed, must run again. The keys stay exact until
    /// retention: two sets, of two and three keys, per build.
    pub(crate) fn register_switch(&self, commit_ts: u64, keys: WriteKeys, charge: Reservation) {
        self.state().switches.push_back((commit_ts, keys, charge));
    }

    /// Registers the write keys of the commit at `commit_ts`, charged by
    /// `charge`, in a database of memory cap `cap` (TS-16 step 5). A set
    /// charged more than Qw is folded into summaries at once; otherwise it
    /// is kept exact, and the oldest exact sets are folded until the exact
    /// sets hold at most Qw (TS-15 Summaries).
    pub(crate) fn register(&self, commit_ts: u64, keys: WriteKeys, charge: Reservation, cap: u64) {
        let qw = self.qw(cap);
        let mut st = self.state();
        if charge.bytes() > qw {
            st.fold(commit_ts, &keys, charge);
            return;
        }
        st.exact_bytes += charge.bytes();
        st.exact.push_back((commit_ts, keys, charge));
        while st.exact_bytes > qw {
            let (ts, keys, charge) = st.exact.pop_front().expect("bytes above Qw");
            st.exact_bytes -= charge.bytes();
            st.fold(ts, &keys, charge);
        }
    }

    /// Registers the write keys of a large commit at `commit_ts` as one
    /// summary per tree, from its lowest to its highest key in `ranges`,
    /// charged by `charge` (TS-15 Summaries: a large commit's keys are
    /// summarised at once, design D3). A summary holds every key between
    /// its bounds, so it hides no conflict.
    pub(crate) fn register_ranges(
        &self,
        commit_ts: u64,
        ranges: &BTreeMap<u64, (Vec<u8>, Vec<u8>)>,
        charge: Reservation,
    ) {
        let keys: Vec<(u64, Box<[u8]>)> = ranges
            .iter()
            .flat_map(|(t, (lo, hi))| [(*t, lo.as_slice().into()), (*t, hi.as_slice().into())])
            .collect();
        self.state().fold(commit_ts, &WriteKeys::new(keys), charge);
    }

    /// The charge of [`Committed::register_ranges`] for `ranges`.
    pub(crate) fn ranges_charge(ranges: &BTreeMap<u64, (Vec<u8>, Vec<u8>)>) -> u64 {
        ranges
            .values()
            .map(|(lo, hi)| WriteKeys::charge_of(lo) + WriteKeys::charge_of(hi))
            .sum()
    }

    /// Withdraws the write keys of the commit at `commit_ts`, which is
    /// being undone (TS-16 step 6 undo, item 4). Keys already folded stay
    /// in their summaries until retention drops them: a summary of an
    /// undone commit can only add a false conflict.
    pub(crate) fn withdraw(&self, commit_ts: u64) {
        let mut st = self.state();
        if st.exact.back().is_some_and(|s| s.0 == commit_ts) {
            let (_, _, charge) = st.exact.pop_back().expect("checked");
            st.exact_bytes -= charge.bytes();
        }
        if st.switches.back().is_some_and(|s| s.0 == commit_ts) {
            st.switches.pop_back();
        }
    }

    /// Frees the exact sets of commits at or below `horizon`, and the
    /// summaries whose `max_ts` is at or below it (TS-15 Retention):
    /// `horizon` is the oldest snapshot of any running serializable
    /// transaction, so no validation can need them. Returns how many sets
    /// and summaries were freed.
    pub(crate) fn collect(&self, horizon: u64) -> usize {
        let mut st = self.state();
        let mut n = 0;
        while st.exact.front().is_some_and(|s| s.0 <= horizon) {
            let (_, _, charge) = st.exact.pop_front().expect("checked");
            st.exact_bytes -= charge.bytes();
            n += 1;
        }
        while st.switches.front().is_some_and(|s| s.0 <= horizon) {
            st.switches.pop_front();
            n += 1;
        }
        let mut freed = 0;
        st.summaries.retain(|_, list| {
            list.retain(|s| {
                let keep = s.max_ts > horizon;
                if !keep {
                    freed += s.charge();
                    n += 1;
                }
                keep
            });
            !list.is_empty()
        });
        st.summary_bytes -= freed;
        st.trim_summary_charge();
        n
    }

    /// Exact sets held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.state().exact.len()
    }

    /// Tests only: the bytes charged for the exact sets and for the
    /// summaries, and the number of summaries of each tree that has any.
    /// Checks that the reservations held equal the bytes counted.
    #[cfg(test)]
    pub(crate) fn usage(&self) -> (u64, u64, Vec<usize>) {
        let st = self.state();
        let held = st.summary_charge.as_ref().map_or(0, Reservation::bytes);
        assert_eq!(held, st.summary_bytes);
        let charged: u64 = st.exact.iter().map(|e| e.2.bytes()).sum();
        assert_eq!(charged, st.exact_bytes);
        (
            st.exact_bytes,
            st.summary_bytes,
            st.summaries.values().map(VecDeque::len).collect(),
        )
    }

    /// Tests only: Qw for the memory cap `cap`.
    #[cfg(test)]
    pub(crate) fn qw_for(&self, cap: u64) -> u64 {
        self.qw(cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::memory::MemoryAccountant;
    use crate::sync::Arc;
    use crate::test_support::lpg_test;

    /// A reservation from `acct`, as the pool's would be when nothing is
    /// left to evict.
    fn from(acct: &Arc<MemoryAccountant>) -> impl Fn(u64) -> Result<Reservation> + '_ {
        |b| {
            acct.try_reserve(b)
                .ok_or(Error::MemoryLimit { requested: b })
        }
    }

    #[test]
    fn intervals_are_half_open() {
        let p = Interval::point(b"ab");
        assert!(p.contains(b"ab"));
        assert!(!p.contains(b"ab\x00"));
        assert!(!p.contains(b"aa\xff"));
        let q = Interval::prefix(b"a\xff");
        assert_eq!(q.hi.as_deref(), Some(&b"b"[..]));
        assert!(q.contains(b"a\xff\xff\x01"));
        assert!(!q.contains(b"b"));
        assert_eq!(Interval::prefix(b"\xff\xff").hi, None);
        assert_eq!(Interval::prefix(b"").hi, None);
        assert!(Interval::prefix(b"").contains(b"anything"));
    }

    /// A refused reservation merges the intervals of the tree with the
    /// most intervals, which only widens what conflicts; when every tree
    /// holds one interval, the read fails with `MemoryLimit`.
    #[test]
    fn refused_reservations_merge_then_fail() {
        let one = Interval::point(b"k0").charge();
        // Two trees, each with a four-slot list.
        let acct = MemoryAccountant::new(4 * one + 2 * (TREE_NODE + 4 * SLOT));
        let mut r = ReadSet::default();
        for k in [b"k1", b"k5", b"k9"] {
            r.add(from(&acct), 1, Interval::point(k)).unwrap();
        }
        r.add(from(&acct), 2, Interval::point(b"k0")).unwrap();
        // Full: tree 1 (three intervals) merges into [k1, k9 ‖ 0).
        r.add(from(&acct), 2, Interval::point(b"k2")).unwrap();
        assert_eq!(
            r.intervals(1),
            &[Interval {
                lo: b"k1".to_vec(),
                hi: Some(b"k9\x00".to_vec())
            }]
        );
        let keys = WriteKeys::new(vec![(1, b"k3".as_slice().into())]);
        assert!(r.overlaps(&keys), "k3 lies in the merged interval");
        assert!(acct.used() <= 4 * one + 2 * (TREE_NODE + 4 * SLOT));
        // Tree 2 now merges, then nothing is left to merge.
        let big = Interval::point(&[7u8; 300]);
        assert!(matches!(
            r.add(from(&acct), 3, big),
            Err(Error::MemoryLimit { .. })
        ));
        assert_eq!(r.intervals(2).len(), 1);
        drop(r);
        assert_eq!(acct.used(), 0);
    }

    /// A raised bound that needs a longer buffer merges too (rmp #636): the
    /// interval raised may be one of those merged, and only widens.
    #[test]
    fn a_refused_raise_merges_then_fails() {
        let one = Interval::point(b"k0").charge();
        let long = [b'k'; 40];
        // Tree 1 holds the most intervals, then tree 2; no byte is free.
        for raised in [1, 2] {
            let acct = MemoryAccountant::new(5 * one + 2 * (TREE_NODE + 4 * SLOT));
            let mut r = ReadSet::default();
            for (tree, k) in [(1, b"k1"), (1, b"k5"), (1, b"k9"), (2, b"a1"), (2, b"a3")] {
                r.add(from(&acct), tree, Interval::point(k)).unwrap();
            }
            assert_eq!(acct.used(), acct.cap());
            r.extend_last(from(&acct), raised, Some(b"z")).unwrap();
            assert_eq!(r.intervals(1).len(), 3, "a bound that fits its buffer");
            r.extend_last(from(&acct), raised, Some(&[&b"z"[..], &long].concat()))
                .unwrap();
            assert_eq!(r.intervals(1).len(), 1);
            for (tree, k) in [
                (1, &b"k1"[..]),
                (1, b"k9"),
                (2, b"a1"),
                (2, b"a3"),
                (raised, b"zk"),
            ] {
                let keys = WriteKeys::new(vec![(tree, k.into())]);
                assert!(r.overlaps(&keys), "raised {raised}: tree {tree}, {k:?}");
            }
            assert!(matches!(
                r.extend_last(from(&acct), raised, Some(&[0xFF; 4096])),
                Err(Error::MemoryLimit { .. })
            ));
            drop(r);
            assert_eq!(acct.used(), 0);
        }
    }

    /// rmp #136: the read set's heap (allocation counter) stays within the
    /// most it is charged (the accountant's peak, which sees the doubled
    /// list buffers reserved beside the old ones) across the growth of
    /// 200 000 point intervals,
    /// and of 200 000 range intervals with raised upper bounds, over three
    /// trees, with four merges. The only heap allowed
    /// beyond the charge is `IN_FLIGHT`: the interval the caller built and
    /// has not recorded yet.
    #[test]
    fn the_read_set_heap_stays_within_its_charge_over_200_000_intervals() {
        /// The key buffers of the largest interval below: `lo` and `hi` of
        /// at most 8 + 63 + 1 bytes each.
        const IN_FLIGHT: u64 = 2 * (8 + 63 + 1);
        const N: u64 = 200_000;
        for range in [false, true] {
            let acct = MemoryAccountant::new(1 << 30);
            let mut r = ReadSet::default();
            let info = allocation_counter::measure(|| {
                let mut k = Vec::with_capacity(8 + 63);
                for i in 0..N {
                    let tree = i % 3;
                    k.clear();
                    k.extend_from_slice(&i.to_be_bytes());
                    k.resize(8 + (i % 40) as usize, 0xAB);
                    let iv = if range {
                        Interval::prefix(&k)
                    } else {
                        Interval::point(&k)
                    };
                    r.add(from(&acct), tree, iv).unwrap();
                    if range && i % 5 == 0 {
                        // A raise to a longer bound: a new buffer.
                        k.truncate(8);
                        k.resize(8 + (i % 64) as usize, 0xFE);
                        r.extend_last(from(&acct), tree, Some(&k)).unwrap();
                    }
                    if i % 50_000 == 24_999 {
                        assert!(r.merge_largest());
                    }
                }
            });
            let ivs: usize = (0..3).map(|t| r.intervals(t).len()).sum();
            let most = acct.peak();
            println!(
                "range {range}: {ivs} intervals, peak heap {} B, held {} B, most charged {most} B, charged {} B",
                info.bytes_max,
                info.bytes_current,
                r.charged()
            );
            assert!(ivs > 50_000, "{ivs} intervals");
            assert!(
                info.bytes_max <= most + IN_FLIGHT,
                "range {range}: peak heap {} B, most charged {most} B",
                info.bytes_max
            );
            assert!(
                info.bytes_current.max(0) as u64 <= r.charged(),
                "range {range}: heap {} B, charged {} B",
                info.bytes_current,
                r.charged()
            );
            drop(r);
            assert_eq!(acct.used(), 0);
        }
    }

    #[test]
    fn validation_checks_only_commits_after_the_snapshot() {
        let acct = MemoryAccountant::new(1 << 20);
        let c = Committed::default();
        let keys = |k: &[u8]| WriteKeys::new(vec![(1, k.into())]);
        c.register(3, keys(b"x"), acct.try_reserve(1).unwrap(), 1 << 20);
        c.register(5, keys(b"y"), acct.try_reserve(1).unwrap(), 1 << 20);
        let mut r = ReadSet::default();
        r.add(from(&acct), 1, Interval::point(b"x")).unwrap();
        c.validate(3, &r).unwrap();
        assert!(matches!(c.validate(2, &r), Err(Error::Serialization)));
        r.add(from(&acct), 1, Interval::prefix(b"y")).unwrap();
        assert!(matches!(c.validate(4, &r), Err(Error::Serialization)));
        c.withdraw(5);
        c.validate(4, &r).unwrap();
        assert_eq!(c.collect(3), 1);
        assert_eq!(c.len(), 0);
    }

    /// The write keys `keys` of tree `tree`.
    fn wk(tree: u64, keys: &[&[u8]]) -> WriteKeys {
        WriteKeys::new(keys.iter().map(|k| (tree, Box::<[u8]>::from(*k))).collect())
    }

    /// Registers `keys` at `ts` in `c`, charged what the commit path
    /// charges, with Qw forced to `qw`.
    fn reg(c: &Committed, acct: &Arc<MemoryAccountant>, ts: u64, keys: WriteKeys) {
        let charge = acct.try_reserve(keys.charge()).unwrap();
        c.register(ts, keys, charge, 0);
    }

    /// A [`Committed`] with Qw forced to `qw`.
    fn committed(qw: u64) -> Committed {
        Committed {
            forced_qw: Some(qw),
            ..Committed::default()
        }
    }

    /// A read set of the point reads `keys` of `tree`.
    fn reads(acct: &Arc<MemoryAccountant>, tree: u64, keys: &[&[u8]]) -> ReadSet {
        let mut r = ReadSet::default();
        for k in keys {
            r.add(from(acct), tree, Interval::point(k)).unwrap();
        }
        r
    }

    /// Qw is cap / 32 unless a test forces it (TS-08 Quotas).
    #[test]
    fn qw_is_a_thirty_second_of_the_cap() {
        assert_eq!(Committed::default().qw_for(32 << 20), 1 << 20);
        FORCED_QW.with(|f| f.set(Some(7)));
        let forced = Committed::default();
        FORCED_QW.with(|f| f.set(None));
        assert_eq!(forced.qw_for(32 << 20), 7);
    }

    /// A set charged more than Qw is folded at once (TS-15 Summaries): its
    /// tree's summary `[b, d]` conflicts with every read in it (`c` is a
    /// false conflict, which FR-TX-008 permits) and with no read outside
    /// it, of another tree, or of a snapshot at or above its `max_ts`.
    #[test]
    fn a_set_over_qw_folds_into_a_conservative_summary() {
        let acct = MemoryAccountant::new(1 << 20);
        let c = committed(0);
        reg(&c, &acct, 5, wk(1, &[b"b", b"d"]));
        assert_eq!(c.len(), 0);
        let (exact, summarised, per_tree) = c.usage();
        assert_eq!((exact, per_tree), (0, vec![1]));
        assert_eq!(summarised, 2 + ENTRY_OVERHEAD);
        for k in [b"b", b"c", b"d"] {
            let r = reads(&acct, 1, &[k]);
            assert!(matches!(c.validate(4, &r), Err(Error::Serialization)));
            c.validate(5, &r).unwrap();
        }
        c.validate(4, &reads(&acct, 1, &[b"a", b"e", b"d\x00"]))
            .unwrap();
        c.validate(4, &reads(&acct, 2, &[b"c"])).unwrap();
        // A half-open read `[a, b)` ends before `b`; `[a, b ‖ 0)` holds it.
        let mut r = ReadSet::default();
        r.add(
            from(&acct),
            1,
            Interval {
                lo: b"a".to_vec(),
                hi: Some(b"b".to_vec()),
            },
        )
        .unwrap();
        c.validate(4, &r).unwrap();
        r.add(from(&acct), 1, Interval::prefix(b"")).unwrap();
        assert!(matches!(c.validate(4, &r), Err(Error::Serialization)));
        drop(r);
        assert_eq!(c.collect(4), 0);
        assert_eq!(c.collect(5), 1);
        assert_eq!(c.usage(), (0, 0, vec![]));
        assert_eq!(acct.used(), 0);
    }

    /// The exact sets stay at most Qw: registering past it folds the
    /// oldest, and a tree keeps at most eight summaries, its two oldest
    /// merging, with the highest `max_ts` of the two.
    #[test]
    fn the_oldest_sets_fold_and_a_tree_keeps_eight_summaries() {
        let acct = MemoryAccountant::new(1 << 20);
        let one = WriteKeys::charge_of(b"k00");
        let c = committed(2 * one);
        for ts in 1..=12u64 {
            let k = format!("k{ts:02}");
            reg(&c, &acct, ts, wk(1, &[k.as_bytes()]));
            let (exact, _, per_tree) = c.usage();
            assert!(exact <= 2 * one);
            assert!(per_tree.iter().all(|&n| n <= SUMMARIES_PER_TREE));
        }
        // 11 and 12 exact; 1 to 10 folded into 8 summaries: the first
        // merge took 1 and 2, the second (1..2) and 3.
        assert_eq!(c.len(), 2);
        let st = c.state();
        let list = &st.summaries[&1];
        assert_eq!(list.len(), SUMMARIES_PER_TREE);
        assert_eq!(&*list[0].lo, b"k01");
        assert_eq!(list[0].hi(), b"k03");
        assert_eq!(list[0].max_ts, 3);
        assert_eq!(list[7].max_ts, 10);
        drop(st);
        // k02, folded into the oldest summary, still conflicts with a
        // reader that predates commit 2, and with none from commit 3 on.
        let r = reads(&acct, 1, &[b"k02"]);
        assert!(matches!(c.validate(1, &r), Err(Error::Serialization)));
        c.validate(3, &r).unwrap();
        // Retention drops the summaries and sets at or below the horizon.
        assert_eq!(c.collect(3), 1);
        assert_eq!(c.usage().2, vec![7]);
        assert_eq!(c.collect(11), 8);
        assert_eq!(c.len(), 1);
        drop(r);
        assert_eq!(c.collect(12), 1);
        assert_eq!(acct.used(), 0);
    }

    lpg_test! {
        /// No false negative (TS-15 Summaries, Correctness), against an exact
        /// oracle on seeded random histories: commits of random keys of four
        /// trees under several Qw, collected at random horizons, validated for
        /// random point and prefix reads at every snapshot at or above the
        /// horizon. Whenever an exact set of an earlier commit above the
        /// snapshot overlaps the reads, the summarised state fails the
        /// validation too.
        fn summaries_never_hide_a_conflict_on_random_histories(ctx) {
            use rand::RngExt;
            use rand::rngs::ChaCha8Rng;
            let mut rng = ctx.stream("histories");
            let acct = MemoryAccountant::new(1 << 24);
            let key = |rng: &mut ChaCha8Rng| -> Vec<u8> {
                (0..rng.random_range(1..=3))
                    .map(|_| rng.random_range(b'a'..=b'h'))
                    .collect()
            };
            let mut false_conflicts = 0u32;
            for qw in [0, 200, 1_000, u64::MAX] {
                let c = committed(qw);
                let mut oracle: Vec<(u64, WriteKeys)> = Vec::new();
                let mut horizon = 0;
                for ts in 1..=2_000u64 {
                    let n = rng.random_range(1..=6);
                    let keys: Vec<(u64, Box<[u8]>)> = (0..n)
                        .map(|_| (rng.random_range(0..4), key(&mut rng).into()))
                        .collect();
                    oracle.push((ts, WriteKeys::new(keys.clone())));
                    reg(&c, &acct, ts, WriteKeys::new(keys));
                    if rng.random_range(0..10) == 0 {
                        horizon = rng.random_range(horizon..=ts);
                        c.collect(horizon);
                    }
                    let (exact, _, per_tree) = c.usage();
                    assert!(exact <= qw);
                    assert!(per_tree.iter().all(|&n| n <= SUMMARIES_PER_TREE));
                    let mut r = ReadSet::default();
                    for _ in 0..rng.random_range(1..=3) {
                        let k = key(&mut rng);
                        let iv = if rng.random_range(0..2) == 0 {
                            Interval::point(&k)
                        } else {
                            Interval::prefix(&k[..1])
                        };
                        r.add(from(&acct), rng.random_range(0..4), iv).unwrap();
                    }
                    let snapshot = rng.random_range(horizon..=ts);
                    let real = oracle
                        .iter()
                        .any(|(t, keys)| *t > snapshot && r.overlaps(keys));
                    let got = c.validate(snapshot, &r).is_err();
                    assert!(got || !real, "qw {qw} ts {ts} snapshot {snapshot}");
                    false_conflicts += u32::from(got && !real);
                }
                if qw == u64::MAX {
                    assert_eq!(c.usage().1, 0, "nothing folds under an unbounded Qw");
                }
                c.collect(u64::MAX);
                assert_eq!(c.usage(), (0, 0, vec![]));
            }
            assert!(false_conflicts > 0, "the tiny quotas summarised something");
            assert_eq!(acct.used(), 0);
        }
    }

    /// The bound (TS-15 Summaries, Bound): under a serializable reader that
    /// never ends, so nothing is collected, 10⁵ commits keep the charge at
    /// most Qw plus eight summaries of at most 2 × `MAX_KEY` + 48 bytes per
    /// tree; once the horizon passes them, everything is freed.
    #[test]
    fn memory_stays_bounded_under_a_long_reader_for_a_hundred_thousand_commits() {
        use crate::storage::btree::MAX_KEY;
        const TREES: u64 = 4;
        let acct = MemoryAccountant::new(1 << 30);
        let qw = 64 << 10;
        let c = committed(qw);
        let bound = qw + TREES * SUMMARIES_PER_TREE as u64 * (2 * MAX_KEY as u64 + ENTRY_OVERHEAD);
        let mut peak = 0;
        for ts in 1..=100_000u64 {
            let keys = (0..3)
                .map(|i| {
                    (
                        (ts + i) % TREES,
                        Box::<[u8]>::from(&(ts * 3 + i).to_be_bytes()[..]),
                    )
                })
                .collect();
            reg(&c, &acct, ts, WriteKeys::new(keys));
            peak = peak.max(acct.used());
        }
        let (exact, summarised, per_tree) = c.usage();
        assert!(exact <= qw);
        assert_eq!(per_tree, vec![SUMMARIES_PER_TREE; TREES as usize]);
        assert!(exact + summarised <= bound);
        assert!(peak <= bound, "peak {peak} bound {bound}");
        // The reader that started before commit 1 still conflicts with a
        // key of commit 1, long folded.
        let first = 3u64.to_be_bytes();
        let r = reads(&acct, 1, &[&first]);
        assert!(matches!(c.validate(0, &r), Err(Error::Serialization)));
        drop(r);
        c.collect(100_000);
        assert_eq!(c.usage(), (0, 0, vec![]));
        assert_eq!(acct.used(), 0);
    }
}

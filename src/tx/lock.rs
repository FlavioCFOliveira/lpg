//! The lock table (TS-15 Lock table, Queue, Deadlocks).
//!
//! Transactions lock resources in two modes, S and X; X conflicts with
//! every mode, S only with X. Locks are held until the transaction ends
//! (TS-16 step 10).
//!
//! - **Queue.** A request is granted when it conflicts with no lock that
//!   another transaction holds and with no earlier waiting request;
//!   otherwise it waits, in arrival order. PostgreSQL makes a request that
//!   conflicts with a waiter's request wait the same way (`lock->waitMask`,
//!   R-PG @ `1f22453` `src/backend/storage/lmgr/lock.c:1135-1145`), so a
//!   stream of S requests cannot keep an X request waiting without bound
//!   (FR-IDX-006).
//! - **Upgrade.** A request for X by a holder of S waits only for the other
//!   holders of S and goes ahead of every waiting request, as PostgreSQL
//!   puts a requester that already holds a conflicting lock ahead of the
//!   waiters it conflicts with (`src/backend/storage/lmgr/proc.c:1251-1266`)
//!   and Neo4j upgrades in place (`ForsetiClient.java:784-802`).
//! - **Deadlocks.** Checked when a request would wait: a depth-first search
//!   of the waits-for graph from the requester. Edges run from a waiting
//!   request to every other transaction that holds a conflicting lock and,
//!   except for an upgrade, to every earlier waiting request that conflicts
//!   with it. If the search returns to the requester, the request closes a
//!   cycle: it is refused with [`Error::Deadlock`] (GQLSTATUS 50N05) and the
//!   requester aborts (FR-TX-007). PostgreSQL's `FindLockCycleRecurse`
//!   searches the same graph, hard edges to holders and soft edges to
//!   earlier waiters, and reports a deadlock only for a cycle through the
//!   start point (R-PG `src/backend/storage/lmgr/deadlock.c:444-530`); it
//!   runs after `deadlock_timeout` and may pick another victim, which TS-15
//!   rejects. The search follows each transaction once and reads each queue
//!   at most twice, once per mode, so its work grows with the requests and
//!   the holders it reaches and not with their square
//!   ([`Table::closes_cycle`]). Whether a cycle exists does not depend on
//!   the order of the search, so the victim is the requester that closes it.
//! - **Stops.** A waiting request also ends when its transaction is
//!   cancelled, terminated or timed out: the stop sets the status, then
//!   wakes the waiters ([`LockTable::wake`]). The stopped request leaves the queue, which may grant the
//!   requests behind it, as PostgreSQL's `LockErrorCleanup` removes a
//!   cancelled waiter with `RemoveFromWaitQueue`, which wakes the waiters
//!   behind it (R-PG @ `71e406c` `src/backend/storage/lmgr/proc.c:821-860`,
//!   `lock.c:2077`, `1824`).
//!   A request granted before it sees the stop keeps its lock, which the
//!   transaction's abort releases.
//! - **Release.** A transaction that ends releases every lock it holds and
//!   grants, resource by resource, the waiting requests the queue rule now
//!   allows. It gives the table's mutex back after every [`RELEASE_CHUNK`]
//!   locks, as PostgreSQL's `LockReleaseAll` holds one partition's lock at a
//!   time (R-PG @ `5bd2e23` `src/backend/storage/lmgr/lock.c:2506-2600`), so
//!   others can see some of its locks released and the rest still held.
//!   That is safe:
//!   - Strict two-phase locking orders two transactions by a lock that one
//!     releases and the other takes. The release starts only once the
//!     commit is published or the transaction aborted, and takes no lock
//!     after it, so whoever takes one of its locks comes after its end
//!     whichever locks are still to be released.
//!   - A request for a lock still to be released waits, and the release
//!     reaches that lock: nothing in between can fail or wait for another
//!     transaction.
//!   - The releasing transaction waits for no lock, so it has no edge of
//!     the waits-for graph and an edge to it closes no cycle.
//!   - One resource is released, and its waiters granted, in one critical
//!     section, so the queue order holds.
//!   - An escalation ([`LockTable::release_where`]) releases locks that the
//!     graph's X lock, which it keeps, covers: every other writer of the
//!     graph needs the graph's S lock first.
//! - **Waking.** The waiters wait on one condition variable, whose mutex,
//!   the gate, is not the table's. A waiter takes the gate while it holds
//!   the table, checks its status, gives the table back and waits. Whoever
//!   ends a wait first changes the table (a grant) or the status (a stop),
//!   then passes through the gate and wakes the waiters. The waiter thus
//!   either saw the change or already waits, and no wake-up is lost. The
//!   gate is held for one status check, never while the table is taken, so
//!   a stop, which can come from the `Drop` of a public handle on an
//!   asynchronous thread, waits for no work on the table (rmp #409).
//!   Releasing in chunks alone would not give that: the mutex is not fair,
//!   so the releasing thread may take it again before a thread that waits
//!   for it runs, and the map holds it too while it grows or shrinks.
//!
//! The table is one mutex over the whole map, with no file I/O, so `loom`
//! explores it as it runs (TS-30).

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use crate::storage::error::{Error, Result};
use crate::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use crate::tx::bulk_latch::BulkLatches;
use crate::tx::status::Reason;

/// A transaction identifier.
pub(crate) type TxId = u64;

/// A lock mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Shared.
    S,
    /// Exclusive.
    X,
}

impl Mode {
    /// Whether a lock in `self` and one in `other`, held by two
    /// transactions, conflict.
    fn conflicts(self, other: Mode) -> bool {
        self == Mode::X || other == Mode::X
    }
}

/// A lockable resource (TS-15 Lock table). The transaction API over trees
/// locks keys and whole trees. Of the graph resources of TS-15, node
/// content, edge and catalog name are the keys that hold them: the node's
/// key in its graph's node tree, the edge's key in its edge tree, and the
/// `(parent_id, name)` key in the catalog tree ([`crate::catalog`],
/// [`crate::storage::graph`]). Graph, schema and node existence have no key
/// and are resources of their own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Resource {
    /// One key of a tree.
    Key {
        /// Tree identifier.
        tree: u64,
        /// The key.
        key: Box<[u8]>,
    },
    /// A whole tree: S for every writer of it, X to drop it.
    Tree(u64),
    /// A graph, by its catalog object identifier: S for every writer of
    /// the graph, X for a fast initial load (TS-26).
    Graph(u64),
    /// A label or an edge type of a graph (schema): S for every writer of
    /// it, X for a constraint creation (TS-18).
    Schema {
        /// The graph's catalog object identifier.
        graph: u64,
        /// The label or edge-type token.
        token: u64,
    },
    /// The existence of a node: X to delete it, S to create or delete an
    /// edge at it. Label and property changes do not take it.
    Existence {
        /// The graph's catalog object identifier.
        graph: u64,
        /// The node's element identifier.
        node: u64,
    },
    /// A value of a uniqueness or node-key constraint: X for every writer
    /// of an element with that value (TS-15 unique value, TS-18).
    Unique {
        /// The constraint's catalog object identifier.
        constraint: u64,
        /// The key encoding of the constrained values ([`crate::types::key`]).
        value: Box<[u8]>,
    },
}

/// Bytes a lock entry is charged besides its key bytes (rmp #130): its
/// slot in the entry map, three times over, because a hash map at a resize
/// holds its old bucket array and the doubled one, each at most 7/8 full
/// (heaptrack measured 23.33 MB and 46.66 MB live together); the holder
/// list's first allocation (four holders); and the owner list's slot,
/// three times over while that `Vec` doubles.
const LOCK_ENTRY: u64 = {
    let slot = size_of::<(Resource, Entry)>() as u64 + 1;
    3 * (slot * 8).div_ceil(7)
        + 4 * size_of::<(TxId, Mode)>() as u64
        + 3 * size_of::<Resource>() as u64
};

impl Resource {
    /// Bytes a lock entry on this resource is charged to the memory cap
    /// with (TS-14, TS-08): [`LOCK_ENTRY`] and twice its key, held by the
    /// entry map and by the owner's list.
    pub(crate) fn charge(&self) -> u64 {
        let key = match self {
            Resource::Key { key, .. } => key.len() as u64,
            Resource::Unique { value, .. } => value.len() as u64,
            Resource::Tree(_)
            | Resource::Graph(_)
            | Resource::Schema { .. }
            | Resource::Existence { .. } => 0,
        };
        2 * key + LOCK_ENTRY
    }
}

/// A waiting request.
#[derive(Debug, Clone, Copy)]
struct Waiter {
    tx: TxId,
    mode: Mode,
    /// An S holder asking for X.
    upgrade: bool,
}

/// The locks of one resource.
#[derive(Debug, Default)]
struct Entry {
    /// Holders, each once, with the strongest mode it holds.
    granted: Vec<(TxId, Mode)>,
    /// Waiting requests in queue order; upgrades first.
    waiting: VecDeque<Waiter>,
}

impl Entry {
    /// The mode `tx` holds, if any.
    fn held(&self, tx: TxId) -> Option<Mode> {
        self.granted.iter().find(|g| g.0 == tx).map(|g| g.1)
    }

    /// Whether the waiter at queue position `i` (or a new request at the
    /// end, `i == waiting.len()`) may be granted now (TS-15 Queue).
    fn grantable(&self, w: Waiter, i: usize) -> bool {
        let held = self
            .granted
            .iter()
            .any(|&(t, m)| t != w.tx && m.conflicts(w.mode));
        if held {
            return false;
        }
        if w.upgrade {
            return true;
        }
        !self
            .waiting
            .iter()
            .take(i)
            .any(|e| e.tx != w.tx && e.mode.conflicts(w.mode))
    }

    /// The transactions a waiter at position `i` waits for: the other
    /// holders of a conflicting lock and, except for an upgrade, every
    /// earlier waiting request that conflicts with it (TS-15 Queue).
    fn blockers(&self, w: Waiter, i: usize, out: &mut Vec<TxId>) {
        for &(t, m) in &self.granted {
            if t != w.tx && m.conflicts(w.mode) {
                out.push(t);
            }
        }
        if !w.upgrade {
            for e in self.waiting.iter().take(i) {
                if e.tx != w.tx && e.mode.conflicts(w.mode) {
                    out.push(e.tx);
                }
            }
        }
    }
}

/// The state under the table's mutex.
#[derive(Debug, Default)]
struct Table {
    entries: HashMap<Resource, Entry>,
    /// The resource each waiting transaction waits on: a transaction makes
    /// one request at a time, so it waits on at most one.
    waits_on: HashMap<TxId, Resource>,
    /// The resources each transaction holds or waits for.
    owned: HashMap<TxId, Vec<Resource>>,
    /// Tests only: holders and requests the deadlock searches read.
    #[cfg(test)]
    searched: std::cell::Cell<usize>,
}

/// Locks released before the table's mutex is given back (module
/// documentation, Release). One under `loom`, so that its small models
/// cross a chunk.
const RELEASE_CHUNK: usize = if cfg!(loom) { 1 } else { 256 };

/// What a deadlock search has read of one resource's lists.
struct Scanned {
    /// The queue position of each waiting transaction.
    at: HashMap<TxId, usize>,
    /// Per [`Mode`]: whether the holders were read for a request in it.
    holders: [bool; 2],
    /// Per [`Mode`]: the end of the queue's prefix read for a request in it.
    queue: [usize; 2],
}

impl Scanned {
    fn new(e: &Entry) -> Scanned {
        let at = e.waiting.iter().enumerate().map(|(i, w)| (w.tx, i));
        Scanned {
            at: at.collect(),
            holders: [false; 2],
            queue: [0; 2],
        }
    }

    /// What the request of `tx` adds to what was read for its mode: the
    /// request, whether to read the holders, and the part of the queue. The
    /// rest was read for an earlier request of the same mode, whose
    /// blockers there are the same.
    fn unread(&mut self, e: &Entry, tx: TxId) -> (Waiter, bool, Range<usize>) {
        let i = self.at[&tx];
        let w = e.waiting[i];
        let m = w.mode as usize;
        let holders = !std::mem::replace(&mut self.holders[m], true);
        let from = self.queue[m];
        let to = if w.upgrade { from } else { from.max(i) };
        self.queue[m] = to;
        (w, holders, from..to)
    }
}

/// Entry slots below which the table keeps its capacity when it empties.
const KEEP_SLOTS: usize = 1024;

impl Table {
    /// Gives back the entry map's capacity once it holds less than a
    /// quarter of it. Each entry is charged only while its lock is held
    /// ([`Resource::charge`]), and a hash map never gives its capacity back
    /// by itself, so without this the table kept, uncharged, the slots of
    /// the most locks one transaction ever held: 5.83 MB after deletes of
    /// 5 000 nodes per transaction (rmp #88, heaptrack). The quarter gives
    /// hysteresis, so a table that fills and empties repeatedly does not
    /// reallocate on every release.
    ///
    /// An empty map forgets its removed entries. The marks they leave take
    /// slots, so without this a table that fills and empties repeatedly
    /// doubled when half full, and held twice what its locks are charged
    /// ([`LOCK_ENTRY`]). They are more on ARM64, whose groups of slots are
    /// smaller (hashbrown 0.17 `RawTableInner::erase`, `reserve_rehash`).
    fn shrink(&mut self) {
        if self.entries.is_empty() {
            // `clear` does nothing to an empty map; `drain` resets it.
            self.entries.drain();
        }
        let (len, cap) = (self.entries.len(), self.entries.capacity());
        if cap > KEEP_SLOTS && cap > 4 * len {
            self.entries.shrink_to(len.max(KEEP_SLOTS / 2));
        }
    }
}

impl Table {
    /// Whether a request `w` that would wait on `res` closes a cycle of the
    /// waits-for graph: a depth-first search from the requester's
    /// blockers that reaches the requester (TS-15 Deadlocks).
    ///
    /// Each transaction is followed once. Of each resource, the holders are
    /// read once per mode and each queue position once per mode, whatever
    /// number of its waiters the search follows ([`Scanned`]): the edges
    /// left out lead to transactions already seen.
    fn closes_cycle(&self, res: &Resource, w: Waiter) -> bool {
        let e = &self.entries[res];
        let at = if w.upgrade { 0 } else { e.waiting.len() };
        // Read apart from `scanned`: these edges leave the requester out,
        // and another waiter's edge to it is what closes a cycle.
        let mut next = Vec::new();
        e.blockers(w, at, &mut next);
        self.count(e.granted.len() + at);
        let mut seen: HashSet<TxId> = next.iter().copied().collect();
        let mut scanned: HashMap<&Resource, Scanned> = HashMap::new();
        while let Some(t) = next.pop() {
            let Some(res) = self.waits_on.get(&t) else {
                continue;
            };
            let e = &self.entries[res];
            let s = scanned.entry(res).or_insert_with(|| {
                self.count(e.waiting.len());
                Scanned::new(e)
            });
            let (r, holders, queue) = s.unread(e, t);
            let granted = if holders { &e.granted[..] } else { &[] };
            self.count(granted.len() + queue.len());
            let blockers = granted.iter().copied().chain(
                e.waiting
                    .range(queue)
                    .map(|earlier| (earlier.tx, earlier.mode)),
            );
            for (b, _) in blockers.filter(|&(_, m)| m.conflicts(r.mode)) {
                if b == w.tx {
                    return true;
                }
                if seen.insert(b) {
                    next.push(b);
                }
            }
        }
        false
    }

    /// Tests only: adds `n` to [`Table::searched`].
    fn count(&self, n: usize) {
        #[cfg(test)]
        self.searched.set(self.searched.get() + n);
        #[cfg(not(test))]
        let _ = n;
    }

    /// Releases the lock of `tx` on `res` and grants the waiting requests
    /// this allows. Returns whether `tx` held one, and whether any request
    /// was granted.
    fn release(&mut self, tx: TxId, res: &Resource) -> (bool, bool) {
        let held = self.entries.get_mut(res).is_some_and(|e| {
            let n = e.granted.len();
            e.granted.retain(|g| g.0 != tx);
            e.granted.len() < n
        });
        let woke = self.grant_waiters(res);
        self.remove_unused(res);
        (held, woke)
    }

    /// Removes the entry of `res` if no lock on it is held or awaited.
    fn remove_unused(&mut self, res: &Resource) {
        if self
            .entries
            .get(res)
            .is_some_and(|e| e.granted.is_empty() && e.waiting.is_empty())
        {
            self.entries.remove(res);
        }
    }

    /// Removes the waiting request of `tx` on `res` from the queue and
    /// grants the requests this allows; an `upgrade` keeps its S lock.
    /// Returns whether any was granted.
    fn leave(&mut self, tx: TxId, res: &Resource, upgrade: bool) -> bool {
        self.waits_on.remove(&tx);
        if let Some(e) = self.entries.get_mut(res) {
            e.waiting.retain(|w| w.tx != tx);
        }
        if !upgrade && let Some(owned) = self.owned.get_mut(&tx) {
            // Its last request: a transaction makes one at a time.
            owned.pop();
            if owned.is_empty() {
                self.owned.remove(&tx);
            }
        }
        let woke = self.grant_waiters(res);
        self.remove_unused(res);
        woke
    }

    /// Grants, in queue order, every waiting request on `res` that the
    /// queue rule allows. Returns whether any was granted.
    fn grant_waiters(&mut self, res: &Resource) -> bool {
        let Some(e) = self.entries.get_mut(res) else {
            return false;
        };
        let mut any = false;
        let mut i = 0;
        while i < e.waiting.len() {
            let w = e.waiting[i];
            if e.grantable(w, i) {
                e.waiting.remove(i);
                match e.granted.iter_mut().find(|g| g.0 == w.tx) {
                    Some(g) => g.1 = Mode::X,
                    None => e.granted.push((w.tx, w.mode)),
                }
                self.waits_on.remove(&w.tx);
                any = true;
            } else {
                i += 1;
            }
        }
        any
    }
}

/// How a lock request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Granted {
    /// The transaction already held the lock in this mode or a stronger
    /// one: no new entry.
    Already,
    /// Granted without waiting.
    Now,
    /// Granted after waiting.
    AfterWait,
    /// An S holder's X request, granted now or after waiting: the
    /// holder's entry changes mode, so no new entry.
    Upgraded,
}

/// The lock table of one database.
#[derive(Debug, Default)]
pub(crate) struct LockTable {
    table: Mutex<Table>,
    /// The mutex of `cv` (module documentation, Waking). Taken after
    /// `table`, never before it.
    gate: Mutex<()>,
    /// Waiters wait here; every release that grants wakes them all.
    cv: Condvar,
    /// The latches between a backup and bulk builds, here so that a stop,
    /// which has the lock table, ends their waits too
    /// ([`LockTable::wake`]).
    pub(crate) bulk: BulkLatches,
}

impl LockTable {
    fn table(&self) -> MutexGuard<'_, Table> {
        // The table's updates complete before any call that can panic.
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn gate(&self) -> MutexGuard<'_, ()> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the waiters of the table, after the change that may end their
    /// waits. The caller does not hold the table's mutex.
    fn notify(&self) {
        // A waiter that has not seen the change and does not wait yet holds
        // the gate, so this comes after its wait has begun.
        drop(self.gate());
        self.cv.notify_all();
    }

    /// [`LockTable::lock_unless`] for a transaction nothing stops.
    ///
    /// # Errors
    ///
    /// [`Error::Deadlock`].
    #[cfg(test)]
    pub(crate) fn lock(&self, tx: TxId, res: &Resource, mode: Mode) -> Result<Granted> {
        self.lock_unless(tx, res, mode, || None)
    }

    /// Locks `res` in `mode` for `tx`, waiting while the queue rule
    /// requires (TS-15) and `stopped` returns `None`. Whoever makes
    /// `stopped` return a reason then calls [`LockTable::wake`].
    ///
    /// # Errors
    ///
    /// [`Error::Deadlock`] if waiting would close a cycle of waiting
    /// transactions; the request is then not queued and `tx` keeps the
    /// locks it holds, which the caller releases when it aborts.
    /// [`Error::Stopped`] if `stopped` returns a reason before the request
    /// is granted; the request has then left the queue.
    pub(crate) fn lock_unless(
        &self,
        tx: TxId,
        res: &Resource,
        mode: Mode,
        stopped: impl Fn() -> Option<Reason>,
    ) -> Result<Granted> {
        let mut t = self.table();
        let held = t.entries.get(res).and_then(|e| e.held(tx));
        if held == Some(Mode::X) || held == Some(mode) {
            return Ok(Granted::Already);
        }
        let w = Waiter {
            tx,
            mode,
            upgrade: held == Some(Mode::S),
        };
        let e = t.entries.entry(res.clone()).or_default();
        let at = if w.upgrade { 0 } else { e.waiting.len() };
        if e.grantable(w, at) {
            match e.granted.iter_mut().find(|g| g.0 == tx) {
                Some(g) => g.1 = mode,
                None => {
                    e.granted.push((tx, mode));
                    t.owned.entry(tx).or_default().push(res.clone());
                }
            }
            return Ok(if w.upgrade {
                Granted::Upgraded
            } else {
                Granted::Now
            });
        }
        if t.closes_cycle(res, w) {
            t.remove_unused(res);
            return Err(Error::Deadlock);
        }
        let e = t.entries.get_mut(res).expect("entry created above");
        if w.upgrade {
            // Ahead of every waiter, behind earlier upgrades.
            let i = e.waiting.iter().take_while(|x| x.upgrade).count();
            e.waiting.insert(i, w);
        } else {
            e.waiting.push_back(w);
        }
        t.waits_on.insert(tx, res.clone());
        if !w.upgrade {
            t.owned.entry(tx).or_default().push(res.clone());
        }
        loop {
            let gate = self.gate();
            if let Some(r) = stopped() {
                drop(gate);
                let woke = t.leave(tx, res, w.upgrade);
                drop(t);
                if woke {
                    self.notify();
                }
                return Err(Error::Stopped(r));
            }
            drop(t);
            drop(self.cv.wait(gate).unwrap_or_else(PoisonError::into_inner));
            t = self.table();
            if !t.waits_on.contains_key(&tx) {
                return Ok(if w.upgrade {
                    Granted::Upgraded
                } else {
                    Granted::AfterWait
                });
            }
        }
    }

    /// Wakes the waiters so that each checks its status again
    /// ([`LockTable::lock_unless`], [`BulkLatches`]). It never takes the
    /// table's mutex, so it waits for no work on the table (module
    /// documentation, Waking).
    pub(crate) fn wake(&self) {
        self.notify();
        self.bulk.wake();
    }

    /// Releases every lock `tx` holds (TS-16 step 10, or its abort) and
    /// grants the waiting requests this allows, in chunks (module
    /// documentation, Release). `tx` waits for no lock.
    pub(crate) fn release_all(&self, tx: TxId) {
        let owned = {
            let mut t = self.table();
            debug_assert!(!t.waits_on.contains_key(&tx), "{tx} ends while it waits");
            t.owned.remove(&tx)
        };
        if let Some(owned) = owned {
            self.release(tx, owned);
        }
    }

    /// Releases every lock `tx` holds on a resource `pick` selects (lock
    /// escalation, TS-15 Escalation) and grants the waiting requests this
    /// allows, in chunks (module documentation, Release). `tx` waits for no
    /// lock. Returns the charges of the locks released
    /// ([`Resource::charge`]).
    pub(crate) fn release_where(&self, tx: TxId, pick: impl Fn(&Resource) -> bool) -> u64 {
        // Only the thread of `tx` reads its list, so the list can be away
        // from the table while the locks it names are held.
        let Some(owned) = self.table().owned.remove(&tx) else {
            return 0;
        };
        let (gone, keep): (Vec<Resource>, Vec<Resource>) = owned.into_iter().partition(|r| pick(r));
        self.table().owned.insert(tx, keep);
        self.release(tx, gone)
    }

    /// Releases the locks of `tx` on `gone`, [`RELEASE_CHUNK`] of them per
    /// critical section, and wakes the waiters after each that granted.
    /// Returns the charges of the locks released.
    fn release(&self, tx: TxId, gone: Vec<Resource>) -> u64 {
        let mut gone = gone.into_iter();
        let mut released = 0;
        while gone.len() > 0 {
            let mut woke = false;
            let mut t = self.table();
            for res in gone.by_ref().take(RELEASE_CHUNK) {
                let (held, granted) = t.release(tx, &res);
                if held {
                    released += res.charge();
                }
                woke |= granted;
            }
            if gone.len() == 0 {
                t.shrink();
            }
            drop(t);
            if woke {
                self.notify();
            }
        }
        released
    }

    /// The number of waiting requests, so a test can see a request wait
    /// without timing it.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.table().waits_on.len()
    }

    /// The locks `tx` holds, for tests.
    #[cfg(test)]
    pub(crate) fn held(&self, tx: TxId) -> Vec<(Resource, Mode)> {
        let t = self.table();
        let mut out: Vec<_> = t
            .entries
            .iter()
            .filter_map(|(r, e)| e.held(tx).map(|m| (r.clone(), m)))
            .collect();
        out.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        out
    }

    /// Whether no lock is held or awaited.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        let t = self.table();
        t.entries.is_empty() && t.waits_on.is_empty() && t.owned.is_empty()
    }
}

#[cfg(test)]
mod tests;

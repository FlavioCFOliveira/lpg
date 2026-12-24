//! The plan cache (TS-20 Plan cache; rmp #220).
//!
//! A statement is parsed, bound and planned once, and the result is reused
//! while it is still the result a new compilation would give:
//!
//! * **Key.** The statement text exactly as given, and the session's home
//!   and current schema and graph, which name resolution reads. The text
//!   is not normalised: result column names and error positions come from
//!   it, so two texts that differ in spacing or literals are two entries.
//!   Memgraph instead strips literals into parameters before it looks up
//!   its cache (R-MEMGRAPH @ `dd8267b`
//!   `src/query/cypher_query_interpreter.cpp:109-116, 294-339`, BSL,
//!   orientation only); here a literal can change the plan (a point seek,
//!   an `UNWIND` or `LIMIT` estimate), so literals stay in the key.
//! * **Catalog.** An entry records the timestamp of the latest commit that
//!   wrote the catalog when it was compiled
//!   ([`crate::catalog::Catalog::changed`]); it is used only by a
//!   transaction whose snapshot sees that commit and no later one, that has
//!   not written the catalog itself, while the token count and the number
//!   of registered routines are those it was compiled with. Any schema
//!   change, an index or constraint created, dropped or made ONLINE, a
//!   graph or graph type created or dropped, therefore makes every entry
//!   unusable. DuckDB rebinds a prepared statement when the catalog
//!   version it was bound under changed (R-DUCKDB @ `7d751a9`
//!   `src/main/prepared_statement_data.cpp:31-42, 104`, MIT, studied);
//!   PostgreSQL invalidates cached plans by relation callbacks
//!   (`src/backend/utils/cache/plancache.c:2131`); Memgraph invalidates
//!   its cache on index changes (`PlanInvalidatorForDatabase`,
//!   `src/dbms/database.cpp:174`).
//! * **Reads.** Compiling reads the catalog through the transaction, which
//!   records those reads in a serializable transaction's read set. An
//!   entry keeps the read intervals of its compilation, and a hit records
//!   them again ([`crate::tx::Transaction::replay_reads`]), so isolation is
//!   unchanged.
//! * **Parameters.** The planner reads a parameter's value only to choose
//!   a point seek or an estimate ([`crate::query::plan::PlanDeps`]); an
//!   entry keeps the values it read, and is reused only when they are
//!   equal. Memgraph does not cache a plan specialised to parameter
//!   values (`cypher_query_interpreter.cpp:306-313`).
//! * **Statistics.** An entry keeps the estimates it read. It is replanned
//!   when one diverges by more than 0.75, the divergence of two values
//!   being their difference over the larger, as Neo4j's default
//!   `dbms.cypher.statistics_divergence_threshold` and its
//!   `InstrumentedGraphStatistics.diverges` (orientation only, GPL);
//!   Neo4j's decay of the threshold over time is not followed.
//! * **Size.** At most [`CAPACITY`] entries, the default of Neo4j's
//!   `server.memory.query_cache.per_db_cache_num_entries` and Memgraph's
//!   `query_plan_cache_max_size`; the least recently used is evicted. Each
//!   entry's memory, the parameter values it keeps included, is reserved
//!   from the cap, and the entries together
//!   hold at most a [`BUDGET_SHARE`]th of it: older entries are evicted to
//!   make room, and a plan is not cached when it alone exceeds that share
//!   or the cap refuses it. A reservation that the buffer pool cannot
//!   satisfy by freeing frames evicts entries before it fails
//!   (`Pool::set_reclaim`), so cached plans never make a statement fail
//!   for memory.
//! * **Counters.** Hits and misses go to the metrics sink
//!   ([`crate::obs::names::plan_cache`]).

use std::collections::HashMap;

use crate::catalog::stats::StatKey;
use crate::obs::names::plan_cache::{HITS, MISSES};
use crate::query::binder::SessionCtx;
use crate::query::exec::value_bytes;
use crate::query::plan::Consult;
use crate::storage::btree::Tree;
use crate::storage::memory::Reservation;
use crate::sync::{Arc, Mutex, MutexGuard};
use crate::tx::Transaction;
use crate::tx::conflict::Interval;
use crate::types::Value;

/// Entries the cache holds at most.
pub(crate) const CAPACITY: usize = 1000;

/// The divergence of a statistic past which an entry is replanned.
pub(crate) const DIVERGENCE: f64 = 0.75;

/// The cap's share the entries hold at most: a sixteenth, the share of an
/// operator workspace (Q_op, TS-08 Quotas).
pub(crate) const BUDGET_SHARE: u64 = 16;

/// Bytes charged per entry besides its text, its read intervals and its
/// parameter values: with
/// [`PLAN_BYTES_PER_TEXT_BYTE`], an estimate of the compiled statement's
/// heap that covers the measured heap of every LDBC SNB interactive
/// statement, 4 935 to 29 744 bytes for texts of 128 to 1 246 bytes, at
/// most 0.88 of the estimate (21 statements, test
/// `an_entry_reserves_at_least_the_heap_of_its_plan`, rmp #220 TEST).
const ENTRY_BYTES: u64 = 4096;

/// Bytes charged per byte of statement text for the plan built from it
/// ([`ENTRY_BYTES`]).
const PLAN_BYTES_PER_TEXT_BYTE: u64 = 32;

/// What name resolution reads of the session ([`SessionCtx`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    home_schema: u64,
    home_graph: u64,
    current_schema: u64,
    current_graph: u64,
}

impl Scope {
    pub(crate) fn of(s: &SessionCtx) -> Scope {
        Scope {
            home_schema: s.home_schema,
            home_graph: s.home_graph,
            current_schema: s.current_schema,
            current_graph: s.current_graph,
        }
    }
}

/// The state of the catalog a compilation saw (module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    changed: u64,
    tokens: usize,
    routines: usize,
}

/// The catalog state `tx` compiles against, if it is the latest one and
/// `tx` has not written the catalog: only then is the cache used.
pub(crate) fn version(tx: &Transaction, session: &SessionCtx) -> Option<Version> {
    let core = tx.engine().core();
    let changed = core.catalog.changed();
    if changed > tx.snapshot() || tx.writes_tree(crate::catalog::CATALOG_TREE) {
        return None;
    }
    Some(Version {
        changed,
        tokens: core.catalog.tokens.len(),
        routines: session.procs.len(),
    })
}

/// A compiled statement and what it depends on; `T` is what the
/// executor keeps of it.
pub(crate) struct Entry<T> {
    pub(crate) version: Version,
    pub(crate) reads: Vec<(Tree, Interval)>,
    /// The parameters the planner read, by index, with their values.
    pub(crate) params: Vec<(usize, Value)>,
    /// The estimates the planner read, with their values.
    pub(crate) stats: Vec<(Consult, f64)>,
    pub(crate) compiled: T,
    /// The bytes reserved for it.
    bytes: u64,
    _charge: Reservation,
}

impl<T> Entry<T> {
    /// Whether `params` hold the values the planner read, and no
    /// estimate has diverged under `stats`.
    pub(crate) fn fits(
        &self,
        params: &[Value],
        stats: &std::collections::BTreeMap<StatKey, u64>,
    ) -> bool {
        self.params
            .iter()
            .all(|(i, v)| params.get(*i).is_some_and(|p| p == v))
            && self
                .stats
                .iter()
                .all(|(c, old)| !diverges(*old, c.value(stats)))
    }
}

/// Whether estimate `new` diverges from `old` (module documentation): by
/// more than [`DIVERGENCE`] of the larger, or in whether it is finite.
pub(crate) fn diverges(old: f64, new: f64) -> bool {
    if !old.is_finite() || !new.is_finite() {
        return !(old == new || (old.is_nan() && new.is_nan()));
    }
    let max = old.max(new);
    max > 0.0 && (old - new).abs() / max > DIVERGENCE
}

/// The entries of one statement text, by scope, with their last use.
type Variants<T> = Vec<(Scope, Arc<Entry<T>>, u64)>;

struct Lru<T> {
    map: HashMap<Box<str>, Variants<T>>,
    len: usize,
    clock: u64,
    /// The bytes the entries reserved.
    bytes: u64,
}

/// The plan cache of one database (module documentation).
pub(crate) struct PlanCache<T> {
    lru: Mutex<Lru<T>>,
}

impl<T> Default for PlanCache<T> {
    fn default() -> PlanCache<T> {
        PlanCache {
            lru: Mutex::new(Lru {
                map: HashMap::new(),
                len: 0,
                clock: 0,
                bytes: 0,
            }),
        }
    }
}

impl<T> std::fmt::Debug for PlanCache<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlanCache").finish_non_exhaustive()
    }
}

impl<T> PlanCache<T> {
    /// The cache, locked. A thread that panicked under the lock may have
    /// left the map and its counts apart, so the cache starts empty again:
    /// its statements are compiled again.
    fn lru(&self) -> MutexGuard<'_, Lru<T>> {
        self.lru.lock().unwrap_or_else(|poisoned| {
            let mut g = poisoned.into_inner();
            g.map.clear();
            g.len = 0;
            g.bytes = 0;
            // The model checkers' mutexes stay poisoned: every later use
            // then empties the cache, which is as correct.
            #[cfg(not(any(loom, shuttle)))]
            self.lru.clear_poison();
            g
        })
    }

    /// The entry of `text` in `scope`, marked used; counted as a hit or a
    /// miss only by [`PlanCache::count`].
    pub(crate) fn get(&self, text: &str, scope: Scope) -> Option<Arc<Entry<T>>> {
        let mut g = self.lru();
        g.clock += 1;
        let now = g.clock;
        let v = g.map.get_mut(text)?;
        let (_, e, used) = v.iter_mut().find(|(s, _, _)| *s == scope)?;
        *used = now;
        Some(e.clone())
    }

    /// An entry of `text` in any scope (its parse is the same in every
    /// scope).
    pub(crate) fn any(&self, text: &str) -> Option<Arc<Entry<T>>> {
        let g = self.lru();
        g.map.get(text)?.first().map(|(_, e, _)| e.clone())
    }

    /// Counts a lookup of `tx`'s database as a hit or a miss.
    pub(crate) fn count(tx: &Transaction, hit: bool) {
        tx.engine()
            .core()
            .sink
            .counter(if hit { HITS } else { MISSES }, 1);
    }

    /// Keeps `compiled` for `text` in `scope`, replacing its entry, if
    /// the cap holds its estimated memory, evicting the least recently
    /// used entry when the cache is full.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert(
        &self,
        tx: &Transaction,
        text: &str,
        scope: Scope,
        version: Version,
        reads: Vec<(Tree, Interval)>,
        params: Vec<(usize, Value)>,
        stats: Vec<(Consult, f64)>,
        compiled: T,
    ) {
        let reads_bytes: usize = reads
            .iter()
            .map(|(_, iv)| 64 + iv.lo.len() + iv.hi.as_ref().map_or(0, Vec::len))
            .sum();
        // Each entry is charged the whole of the values it keeps, which the
        // application or another entry may share: whichever drops a value
        // last, an entry never holds one that is not reserved, and it
        // releases what it reserved.
        let params_bytes: usize = params
            .iter()
            .map(|(_, v)| size_of::<usize>() + value_bytes(v))
            .sum();
        let bytes = ENTRY_BYTES
            + (text.len() as u64) * (1 + PLAN_BYTES_PER_TEXT_BYTE)
            + (reads_bytes + params_bytes) as u64;
        let core = tx.engine().core();
        let budget = core.accountant.cap() / BUDGET_SHARE;
        if bytes > budget {
            return;
        }
        // Room first: the entries evicted release their reservations.
        {
            let mut g = self.lru();
            g.remove(text, scope);
            while g.bytes + bytes > budget && g.len > 0 {
                g.evict();
            }
        }
        let Ok(charge) = core.pool.reserve(bytes) else {
            return;
        };
        let entry = Arc::new(Entry {
            version,
            reads,
            params,
            stats,
            compiled,
            bytes,
            _charge: charge,
        });
        let mut g = self.lru();
        g.clock += 1;
        let now = g.clock;
        // Another thread may have kept the same statement meanwhile.
        g.remove(text, scope);
        while g.len > 0 && (g.len >= CAPACITY || g.bytes + bytes > budget) {
            g.evict();
        }
        g.map
            .entry(text.into())
            .or_default()
            .push((scope, entry, now));
        g.len += 1;
        g.bytes += bytes;
    }

    /// Evicts the least recently used entry, releasing its memory;
    /// `false` when the cache is empty. The buffer pool calls it when no
    /// frame can be freed for a reservation (`Pool::set_reclaim`).
    pub(crate) fn evict_one(&self) -> bool {
        let mut g = self.lru();
        if g.len == 0 {
            return false;
        }
        g.evict();
        true
    }

    /// Entries held (tests).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lru().len
    }
}

impl<T> Lru<T> {
    /// Removes the least recently used entry.
    fn evict(&mut self) {
        let oldest = self
            .map
            .iter()
            .flat_map(|(t, v)| v.iter().map(move |(s, _, used)| (*used, t, *s)))
            .min_by_key(|(used, _, _)| *used)
            .map(|(_, t, s)| (t.clone(), s));
        if let Some((text, scope)) = oldest {
            self.remove(&text, scope);
        }
    }

    /// Removes the entry of `text` in `scope`, if there is one.
    fn remove(&mut self, text: &str, scope: Scope) {
        let Some(v) = self.map.get_mut(text) else {
            return;
        };
        if let Some(i) = v.iter().position(|(s, _, _)| *s == scope) {
            let (_, e, _) = v.swap_remove(i);
            self.len -= 1;
            self.bytes -= e.bytes;
        }
        if v.is_empty() {
            self.map.remove(text);
        }
    }
}

#[cfg(test)]
mod tests;

//! The executor (rmp #45; [TS-20] Execution, EXPLAIN and PROFILE): pull
//! based, one batch of at most [`BATCH`] rows at a time, on the calling
//! thread.
//!
//! * **Operator interface** ([`Operator`]): `next_batch` returns the next
//!   batch of rows or `None` when exhausted; `reset` makes it start again
//!   (the right side of an `Apply` runs once per left row). Rows are the
//!   statement's frame of slots ([`super::bound::Query::slots`]); a batch
//!   holds its rows in one vector, row after row, so an expression reads a
//!   row as a slice (TS-20 rows of `Value`; DECISION on rmp #45). The pull
//!   trait follows Grafeo @ `3c23dbe`
//!   `crates/grafeo-core/src/execution/operators/mod.rs:302-322`
//!   (`next`, `reset`, `name`) and DataFusion @ `54a4bbf` (a stream the
//!   consumer pulls, `physical-plan/src/execution_plan.rs:696-700`);
//!   adapted: the transaction and the statement state are passed to each
//!   call ([`Cx`]), so an operator tree owns nothing borrowed.
//! * **Cursor** ([`Cursor`]): owns the operator tree and the statement
//!   state and is `Send`, so it can move to a request thread with an
//!   owned transaction (TS-02 "Owned transactions", #39 point 4; the
//!   transaction becomes owned in rmp #47). [`Cursor::set_check`] installs
//!   the status check the cursor calls before each batch and that loops
//!   call every [`CHECK_EVERY`] iterations (#39 point 9; wired by #49).
//! * **Memory** (#39 point 8): an operator that holds rows reserves
//!   through the buffer pool and the memory accountant in chunks of the
//!   larger of the shortfall and [`CHUNK`] bytes ([`Held`]); a refusal
//!   fails the statement with 51N72 and the transaction is aborted. Sort,
//!   aggregation and distinct hold a [`Workspace`] instead (rmp #86, #89,
//!   #90): growth past its quota, or refused by the cap or the
//!   transaction's memory limit, returns `false` and the operator spills
//!   to disk; only its minimum workspace fails the statement.
//! * **Writes** ([`write`]) are blocking: an `INSERT`, `SET` or `REMOVE`
//!   reads all its input before it writes, so a statement sees the
//!   binding table of the one before it and its own writes do not feed its
//!   input (as Neo4j's `Eager`).
//! * **Failure.** Any error of a statement aborts its transaction: its
//!   writes are discarded and later statements fail with 25N05, as a Bolt
//!   failure ends an explicit Neo4j transaction. The error of a row comes
//!   after the rows before it, and only if a consumer asks for more
//!   ([`deferred`], rmp #523).
//! * **PROFILE** ([`profile`]): each operator wrapped in a decorator that
//!   measures it; a normal plan holds no decorator.
//!
//! The internal entry points [`run`], [`profile`] and [`explain`] take
//! the text, the transaction, the session and the parameters; the public
//! API of rmp #47 calls them.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

mod adjacency;
#[cfg(test)]
mod adjacency_tests;
mod ahead;
#[cfg(test)]
mod ahead_tests;
#[cfg(test)]
pub(crate) mod asserting;
#[cfg(test)]
pub(crate) mod bounds_tests;
pub(crate) mod charge;
mod combine;
mod copy;
#[cfg(test)]
mod criteria_tests;
pub(crate) mod deferred;
#[cfg(test)]
mod define_tests;
#[cfg(test)]
mod duration_tests;
#[cfg(test)]
mod element_cache_tests;
#[cfg(test)]
mod feature_tests;
#[cfg(test)]
mod flight_tests;
#[cfg(test)]
mod for_tests;
#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod group_tests;
mod label_sets;
#[cfg(test)]
mod label_sets_tests;
#[cfg(test)]
mod late_tests;
#[cfg(test)]
mod limit_tests;
#[cfg(test)]
mod number_tests;
mod ops;
#[cfg(test)]
mod optional_tests;
#[cfg(test)]
mod oracle_tests;
mod path;
#[cfg(test)]
mod path_join_tests;
#[cfg(test)]
mod path_order_tests;
#[cfg(test)]
mod path_pattern_tests;
#[cfg(test)]
mod path_reach_tests;
#[cfg(test)]
mod path_split_tests;
#[cfg(test)]
mod path_tests;
mod product;
pub(crate) mod profile;
#[cfg(test)]
mod read_set_tests;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod row_error_tests;
#[cfg(test)]
mod spill_ops_tests;
#[cfg(test)]
mod spill_tests;
#[cfg(test)]
mod spill_write_tests;
#[cfg(test)]
mod statement_tests;
pub(crate) mod table;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod unread_tests;
#[cfg(test)]
mod value_query_tests;
pub(crate) mod write;
#[cfg(test)]
mod write_delete_tests;
#[cfg(test)]
mod write_limit_tests;
#[cfg(test)]
mod wrong_data_tests;

/// The operators' spill counters, for the RAM-bound test (rmp #96).
#[cfg(test)]
pub(crate) use ops::spy;

use std::collections::BTreeMap;

use super::binder::{SessionCtx, SessionParams, bind};
use super::bound::{Body, Path, SessionCmd, StatementKind, late_index};
use super::cache::{PlanCache, Scope};
use super::expr::{Env, LabelTest, Slot};
use super::graph_type::GraphType;
use super::plan::{self, Description, Plan, PlanDeps};
use crate::catalog::{Definition, Kind};
use crate::error::Error;
use crate::gqlstatus::record::Operation;
use crate::gqlstatus::{GqlStatus, codes};
use crate::query::ast::EndTransaction;
use crate::storage::counters;
use crate::storage::error::Error as StorageError;
use crate::storage::graph::Graph;
use crate::storage::memory::Reservation;
use crate::sync::Arc;
use crate::tx::{AccessMode, Transaction};
use crate::types::limits::{self, Refused};
use crate::types::{Table, Value};
use charge::{Charges, Ledger};

/// The most rows of a batch (TS-20).
pub(crate) const BATCH: usize = 1024;
/// The reservation chunk of blocking operators (#39 point 8: 128 KiB).
pub(crate) const CHUNK: u64 = 128 * 1024;
/// Iterations between two status checks of a long loop (#39 point 9).
pub(crate) const CHECK_EVERY: usize = 1024;

/// A batch: up to [`BATCH`] rows of `width` slots, row after row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Batch {
    width: usize,
    rows: usize,
    data: Vec<Value>,
    /// What it holds in the statement's memory charges ([`charge`]).
    charges: Charges,
}

impl Batch {
    /// An empty batch of rows of `width` slots.
    pub(crate) fn new(width: usize) -> Batch {
        Batch {
            width,
            rows: 0,
            data: Vec::new(),
            charges: Charges::default(),
        }
    }

    /// Adds the charges of the values it shares with `from`, whose rows it
    /// was filled from ([`charge`]).
    pub(crate) fn inherit(&mut self, from: &Batch) {
        self.charges.inherit(&from.charges);
    }

    /// The number of rows.
    pub(crate) fn len(&self) -> usize {
        self.rows
    }

    /// Whether the batch has no row.
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Row `i`.
    pub(crate) fn row(&self, i: usize) -> &[Value] {
        &self.data[i * self.width..(i + 1) * self.width]
    }

    /// A batch of the rows from `from` on, without the charges of this one.
    pub(crate) fn uncharged_from(&self, from: usize) -> Batch {
        Batch::from_parts(
            self.width,
            self.rows - from,
            self.data[from * self.width..].to_vec(),
        )
    }

    /// Appends a row of `width` values.
    pub(crate) fn push(&mut self, row: &[Value]) {
        debug_assert_eq!(row.len(), self.width);
        self.data.extend_from_slice(row);
        self.rows += 1;
    }

    /// A batch of the `rows` rows of `width` slots in `data`.
    pub(crate) fn from_parts(width: usize, rows: usize, data: Vec<Value>) -> Batch {
        debug_assert_eq!(data.len(), rows * width);
        Batch {
            width,
            rows,
            data,
            charges: Charges::default(),
        }
    }

    /// Keeps the rows `i` with `keep[i]`, in order, moved up in place;
    /// `keep` has one flag per row, and the rows after its last are dropped.
    pub(crate) fn keep_rows(&mut self, keep: &[bool]) {
        debug_assert!(keep.len() <= self.rows);
        let w = self.width;
        let mut k = 0;
        for (i, _) in keep.iter().enumerate().filter(|(_, k)| **k) {
            if k != i {
                for j in 0..w {
                    self.data.swap(k * w + j, i * w + j);
                }
            }
            k += 1;
        }
        self.data.truncate(k * w);
        self.rows = k;
    }

    /// Appends a row, moving its values.
    pub(crate) fn push_owned(&mut self, row: Vec<Value>) {
        debug_assert_eq!(row.len(), self.width);
        self.data.extend(row);
        self.rows += 1;
    }

    /// The rows, each as a vector.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &[Value]> {
        (0..self.rows).map(|i| self.row(i))
    }

    /// The width.
    pub(crate) fn width(&self) -> usize {
        self.width
    }
}

/// The bytes a value holds: its 24 bytes and its heap payload.
pub(crate) fn value_bytes(v: &Value) -> usize {
    24 + match v {
        Value::String(s) => s.len() + 16,
        Value::Bytes(b) => b.len() + 16,
        Value::List(l) => 16 + l.iter().map(value_bytes).sum::<usize>(),
        Value::Record(r) => {
            16 + r
                .iter()
                // The name is a pointer in the field and a counted copy.
                .map(|(n, v)| 32 + n.len() + value_bytes(v))
                .sum::<usize>()
        }
        Value::Path(p) => 16 + 8 * p.len(),
        Value::Duration(_) | Value::Point(_) => 32,
        Value::ZonedDateTime(_) => 96,
        Value::Numeric(_) => crate::types::numeric::BYTES,
        _ => 0,
    }
}

/// The bytes a row holds.
pub(crate) fn row_bytes(row: &[Value]) -> u64 {
    (24 + row.iter().map(value_bytes).sum::<usize>()) as u64
}

/// A status check (rmp #49 wires cancellation, termination and the time
/// limit through it), given the statement's loop iterations so far.
/// Shared, so a nested statement of a procedure checks the same status.
pub(crate) type Check = crate::sync::Arc<dyn Fn(usize) -> Result<(), Error> + Send + Sync>;

/// The counters of a statement's writes, for `ResultStream::summary()`
/// (rmp #47).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub(crate) nodes_created: u64,
    pub(crate) nodes_deleted: u64,
    pub(crate) edges_created: u64,
    pub(crate) edges_deleted: u64,
    pub(crate) properties_set: u64,
    pub(crate) labels_added: u64,
    pub(crate) labels_removed: u64,
    pub(crate) catalog_updates: u64,
}

/// The state of one statement, owned by its cursor.
pub(crate) struct State {
    /// The frame width.
    pub(crate) width: usize,
    /// The parameter values, by index.
    pub(crate) params: Vec<Value>,
    /// The graphs, by index: `None` for one that the statement dropped, and
    /// for a late one that is not in the catalog ([`State::graph`]).
    pub(crate) graphs: Vec<Option<Graph>>,
    /// Their catalog object identifiers, or `late_id`s.
    pub(crate) graph_ids: Vec<u64>,
    /// The paths of the late graphs ([`Plan::late`]).
    pub(crate) late: Vec<Path>,
    /// Whether the statement dropped a graph of its own.
    pub(crate) dropped: bool,
    /// The closed graph type of each graph, `None` for an open one.
    pub(crate) graph_types: Vec<Option<GraphType>>,
    /// The argument rows of the `Apply` operators and subqueries running.
    pub(crate) args: Vec<Vec<Value>>,
    /// Emptied argument rows of `EXISTS` and value queries, for the next
    /// ones (rmp #221): at most one per subquery level.
    pub(crate) spare_args: Vec<Vec<Value>>,
    /// The tables that operands of composite queries read, by index: each is
    /// held by the operator that filled it.
    pub(crate) tables: Vec<crate::sync::Weak<crate::sync::Mutex<combine::Table>>>,
    /// The binding variable definitions, by slot: each is in force while the
    /// run of its body holds it ([`ops::Constant`]).
    pub(crate) constants: Vec<(Slot, crate::sync::Weak<ops::Constant>)>,
    /// The binding tables that the statement's spilled rows hold.
    pub(crate) pins: crate::sync::Arc<crate::types::table::Pins>,
    /// The `EXISTS` and value query subplans, taken out while one runs.
    pub(crate) subs: Vec<Option<Tree>>,
    /// The plan levels on the stack: those of the statement's plan and, in a
    /// statement that a routine runs, of the statements that called it.
    pub(crate) levels: usize,
    /// Per subplan: whether a value query runs once per execution
    /// ([`crate::query::plan::Plan::once`], rmp #227).
    pub(crate) once: Vec<bool>,
    /// The value of each value query that runs once, after its first
    /// evaluation.
    pub(crate) sub_values: Vec<Option<Value>>,
    /// The statement clock.
    pub(crate) now: jiff::Timestamp,
    /// The session: its principal, home and current schema and graph, and
    /// its procedures (nested statements of a procedure run with it).
    pub(crate) session: SessionCtx,
    /// The status check.
    pub(crate) check: Option<Check>,
    /// Loop iterations counted by `tick`.
    pub(crate) iterations: usize,
    /// Rows produced by the scan and seek operators (FR-API-010 checks).
    pub(crate) scan_rows: u64,
    /// Calls of the closed-graph-type check (FR-GQL-004 checks).
    pub(crate) type_checks: u64,
    /// The write counters.
    pub(crate) counters: Counters,
    /// The graph types of the statement's external object references, by URI
    /// ([`Cursor::resolve`]).
    pub(crate) external: BTreeMap<Box<str>, GraphType>,
    /// The warnings the statement raised ([`State::warn`]).
    pub(crate) warnings: Vec<GqlStatus>,
    /// The most bytes the transaction held when an operator reserved
    /// (the request's `peak_memory_bytes` event field, rmp #51).
    pub(crate) peak_memory: u64,
    /// PROFILE's statistics, by operator, when profiling.
    pub(crate) profile: Option<profile::Profiler>,
    /// The algorithm phases of the profiled operator running now
    /// ([`profile::AlgoPhases`]).
    pub(crate) algo_phases: profile::AlgoPhases,
    /// The memory of the batches in flight and of the values built.
    pub(crate) ledger: Ledger,
    /// The decoded records of the elements read last, for a statement
    /// that cannot write (rmp #168); `None` for any other.
    ///
    /// PERF (rmp #682): boxed, as each record kept moves it out and back.
    pub(crate) elements: Option<Box<ElementCache>>,
    /// The adjacency of the nodes whose edges `Expand(Into)` checks again
    /// and again (rmp #535).
    pub(crate) adjacency: adjacency::Adjacency,
    /// The nodes of the labels it tests again and again (rmp #680).
    pub(crate) label_sets: label_sets::LabelSets,
}

impl State {
    /// Raises the warning `status` (class 01): the statement goes on, and
    /// its summary has one status object for it, however often it is raised
    /// (GA08).
    pub(crate) fn warn(&mut self, status: GqlStatus) {
        if !self.warnings.contains(&status) {
            self.warnings.push(status);
        }
    }
}

/// The decoded record of an element, or its absence from every graph of
/// the statement.
#[derive(Debug)]
enum ElementRecord {
    Node(crate::storage::graph::NodeBytes),
    Edge(crate::storage::graph::EdgeRecord),
    Missing,
}

/// The decoded records of the elements a read statement read last
/// (rmp #168, #181).
///
/// An expression reads an element's properties one at a time, and each
/// read fetched and decoded the whole record again: a row of IC9 read
/// each message's record five times and each friend's three times. The
/// cache keeps the decoded record of the elements read last, so a row
/// reads each element once, as PostgreSQL deforms a tuple once into its
/// slot and serves each attribute from it (R-PG @ `71e406c`
/// `src/include/executor/tuptable.h` `slot_getattr`, `tts_nvalid`), and
/// Memgraph serves properties from the vertex it holds (R-MG @ `dd8267b`
/// `src/storage/v2/vertex_accessor.cpp` `GetProperty`).
///
/// **Size: the working set of a batch** (rmp #181). Operators pass
/// batches of up to [`BATCH`] rows, so consecutive operators on the same
/// elements (a label filter, a property filter and a projection after an
/// expansion) each read every element of the batch before the next one
/// starts. A cache smaller than a batch's elements (the 8 records of
/// rmp #168) misses on each of them, and each operator read the record
/// again: 3 reads per message in IC9. The cache keeps, first in first out,
/// [`ElementCache::SIZE`] records at first, which holds the
/// elements of a batch of rows of up to four elements each. PostgreSQL
/// and DuckDB carry the decoded values with the row instead (a slot per
/// plan node; a vector per column); that changes every operator, while
/// this keeps the operators and the [`super::expr::Env`] reads as they
/// are.
///
/// **Growth** (rmp #682). A statement whose rows come back to the same
/// elements, such as the forums of the messages of BI4, reads their records
/// again and again when it has more of them than the cache holds; one that
/// reads each record once gains nothing from a larger cache, and lost a fifth
/// of its time to one (IC5 and IC9 with 131 072 records). What the full cache
/// answers tells them apart: records that are asked for again after half of
/// the cache was replaced would be asked for again after all of it was, too.
/// So the limit doubles once the records of the older half that were asked
/// for again are one [`ElementCache::GROWS`]-th of the limit, counted within
/// as many insertions as the limit. Nothing is kept about the records
/// dropped, so a loop over more records than the cache holds, always in the
/// same order, gives no sign and is read again each time. A limit that grew
/// stays until the cache is emptied; it does not grow while memory is short
/// ([`Cx::memory_is_short`]).
///
/// **Memory.** Every record kept is charged to a [`Workspace`] of the
/// statement (TS-20 Memory: the transaction's memory limit and the
/// cap), in [`CHUNK`]s up to the operator quota; when the workspace
/// cannot grow, the oldest records are dropped to make room, and a
/// record is not kept when nothing is left to drop. A record larger
/// than [`ElementCache::MAX_RECORD_BYTES`] is never kept. A refusal never
/// fails the statement: a record not kept is read again, as without the
/// cache. For the same reason the cache gives all its memory back when an
/// operator is refused what it cannot work without (rmp #656).
///
/// It holds records only for a statement that cannot write (a read
/// statement, [`StatementKind::Read`]): the snapshot and the
/// transaction's own changes do not move while it runs, so a cached
/// record is the one a new read would return.
#[derive(Debug, Default)]
pub(crate) struct ElementCache {
    /// The number of each record kept, in the order of insertion, by `(is a
    /// node, identifier)`.
    map: std::collections::HashMap<(bool, u64), u64, IdHash>,
    /// The records kept, oldest first.
    ///
    /// PERF (rmp #670): the records are in a queue, which fills and empties
    /// in memory order, and not in the map, whose buckets a look-up, an
    /// insertion and a removal each touch at random: a quarter of the bytes.
    kept: std::collections::VecDeque<Kept>,
    /// The number of the first record of `kept`.
    first: u64,
    /// How often the limit doubled.
    doublings: u32,
    /// The records dropped to make room for others since `again` was 0.
    replaced: usize,
    /// The records of the older half of a full cache asked for again.
    again: usize,
    /// How many of the first of `kept` are that older half: none while the
    /// cache is not full.
    old: usize,
    /// The memory charged for the records kept.
    ws: Workspace,
}

/// A record of [`ElementCache`].
///
/// PERF (rmp #680): a statement that reads a few thousand records allocates
/// the queue again and copies it as it grows, and the page faults of that are
/// a visible part of a short read, so what describes a record takes 16 bytes.
#[derive(Debug)]
struct Kept {
    id: u64,
    /// The label it was read to test, until it serves something else or is
    /// counted; [`Kept::NONE`] then ([`label_sets`]).
    label: u32,
    /// The bytes charged for it.
    bytes: u16,
    node: bool,
    /// Whether it is counted in [`ElementCache::again`].
    again: bool,
    rec: ElementRecord,
}

/// The largest charge of a record fits [`Kept::bytes`].
const _: () =
    assert!(ElementCache::MAX_RECORD_BYTES + ElementCache::ENTRY_BYTES <= u16::MAX as usize);

impl Kept {
    /// [`label_sets::NO_LABEL`], and any label whose number does not fit:
    /// tests of that one read the records.
    const NONE: u32 = u32::MAX;

    /// The label whose tests alone it served, or [`label_sets::NO_LABEL`].
    fn label(&self) -> u64 {
        match self.label {
            Kept::NONE => label_sets::NO_LABEL,
            l => u64::from(l),
        }
    }
}

/// The hasher of [`ElementCache`]: FxHash's multiply-rotate step
/// (rustc-hash 1.1.0 `src/lib.rs` `FxHasher::add_to_hash`, MIT or
/// Apache-2.0, as rustc used it) over
/// the key's words. The keys are element identifiers the engine assigns,
/// not values a client chooses, and the operator quota bounds the entries
/// of the map, so a collision-heavy key set costs at most a bounded scan;
/// SipHash's per-key cost was measured at 2-3 % of an SNB IC5 replay whose
/// records are each read once (rmp #181).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }

    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

/// The hasher builder of [`ElementCache`].
type IdHash = std::hash::BuildHasherDefault<IdHasher>;

impl ElementCache {
    /// The most records kept at first: four per row of a batch (type
    /// documentation).
    pub(crate) const SIZE: usize = 4 * BATCH;

    /// The limit doubles when one record in this many of it is asked for
    /// again in the older half (type documentation). On LDBC SNB SF1, BI4 and
    /// BI11 have 2 and 5 times that share, and IC3, IC5 and IC9 none.
    const GROWS: usize = 16;

    /// The largest record kept, in the bytes [`ElementCache::record_bytes`]
    /// counts: a node's encoded record, an edge's decoded values.
    pub(crate) const MAX_RECORD_BYTES: usize = 4 << 10;

    /// The bytes charged for one entry besides its record: its share of
    /// the map's buckets (at most 16/7 slots of key, number and control
    /// byte) and of the queue (at most two records without what they point
    /// to, and one more in the buffer they move from while it doubles, when
    /// the map has two slots); checked by `the_cache_is_bounded_and_charged`.
    const ENTRY_BYTES: usize = 272;

    /// The bytes `rec` holds.
    fn record_bytes(rec: &ElementRecord) -> usize {
        let props = |p: &[(u64, Value)]| p.iter().map(|(_, v)| 8 + value_bytes(v)).sum::<usize>();
        match rec {
            ElementRecord::Node(n) => n.len(),
            ElementRecord::Edge(e) => 24 + props(&e.props),
            ElementRecord::Missing => 0,
        }
    }

    /// The record of an element, if kept, for a test of `label` or, with
    /// [`label_sets::NO_LABEL`], for anything else.
    ///
    /// PERF (rmp #682): one comparison more than without growth while the cache
    /// is not full, as an expression calls it for each property it reads.
    #[inline]
    fn get(&mut self, node: bool, id: u64, label: u64) -> Option<&ElementRecord> {
        let n = self.map.get(&(node, id))?;
        let at = (n - self.first) as usize;
        let k = self.kept.get_mut(at)?;
        if label == label_sets::NO_LABEL {
            k.label = Kept::NONE;
        }
        if at < self.old && !k.again {
            k.again = true;
            self.again += 1;
        }
        Some(&k.rec)
    }

    /// The most records kept now: [`ElementCache::SIZE`], or what a test set,
    /// doubled as often as the statement gave reason to.
    fn limit(&self) -> usize {
        Self::first_limit() << self.doublings
    }

    /// [`ElementCache::SIZE`], or what a test set.
    fn first_limit() -> usize {
        #[cfg(test)]
        if let Some((_, n)) = label_sets::TUNED.get() {
            return n;
        }
        Self::SIZE
    }

    /// Makes room for one more record in a cache that holds as many as its
    /// limit: doubles the limit, or drops the oldest record.
    fn make_room(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let limit = self.limit();
        let grows = self.again * Self::GROWS >= limit && self.again > 0;
        if grows || self.replaced >= limit {
            (self.replaced, self.again) = (0, 0);
        }
        if grows && !cx.memory_is_short() {
            self.doublings += 1;
            return Ok(());
        }
        self.replaced += 1;
        self.evict(cx)?;
        Ok(())
    }

    /// How often the limit doubled (tests).
    #[cfg(test)]
    pub(super) fn doublings(&self) -> u32 {
        self.doublings
    }

    /// The number of records kept.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    /// The bytes the workspace holds reserved (tests).
    #[cfg(test)]
    pub(crate) fn reserved(&self) -> u64 {
        self.ws.reserved()
    }

    /// Drops the oldest record, gives its bytes back and counts it if it
    /// served tests of one label alone and is not counted yet
    /// ([`label_sets`]); `false` when the cache is empty.
    fn evict(&mut self, cx: &mut Cx<'_>) -> Result<bool, Error> {
        let Some(old) = self.kept.pop_front() else {
            return Ok(false);
        };
        self.first += 1;
        self.map.remove(&(old.node, old.id));
        self.ws.give_back(u64::from(old.bytes));
        // Large records replace many small ones when the quota is reached:
        // the buffers follow, since only the records kept are charged.
        let n = self.kept.len();
        if 2 * n < self.kept.capacity() {
            self.kept.shrink_to(n + n / 2);
            self.map.shrink_to(n + n / 2);
        }
        cx.count_label_read(old.label(), old.id)?;
        Ok(true)
    }

    /// Drops every record and gives the memory back; whether it held any.
    fn empty(&mut self) -> bool {
        let had = self.ws.reserved() > 0;
        *self = ElementCache::default();
        had
    }

    /// Keeps `rec`, read for a test of `label` or for anything else, charging
    /// it to the workspace (type documentation).
    ///
    /// # Errors
    ///
    /// Errors of the pool other than a refusal ([`Workspace::try_grow`]).
    fn insert(
        &mut self,
        cx: &mut Cx<'_>,
        node: bool,
        id: u64,
        rec: ElementRecord,
        label: u64,
    ) -> Result<(), Error> {
        let size = Self::record_bytes(&rec);
        // A record is inserted only after a miss, so the key is new.
        debug_assert!(!self.map.contains_key(&(node, id)));
        if size > Self::MAX_RECORD_BYTES {
            return cx.count_label_read(label, id);
        }
        if self.map.len() >= self.limit() {
            self.make_room(cx)?;
        }
        // At most `MAX_RECORD_BYTES` and `ENTRY_BYTES`, checked beside `Kept`.
        let bytes = (size + Self::ENTRY_BYTES) as u16;
        while !self.ws.try_grow(cx, u64::from(bytes))? {
            if !self.evict(cx)? {
                return Ok(());
            }
        }
        self.map
            .insert((node, id), self.first + self.kept.len() as u64);
        self.kept.push_back(Kept {
            id,
            label: u32::try_from(label).unwrap_or(Kept::NONE),
            bytes,
            node,
            again: false,
            rec,
        });
        let (len, limit) = (self.kept.len(), self.limit());
        self.old = if len >= limit { limit / 2 } else { 0 };
        // Tests of a label pay for its set ([`label_sets`]) after as many
        // other records as in a cache that did not grow: one that keeps its
        // records longer would put the set off (IC6).
        if let Some(at) = len.checked_sub(1 + Self::first_limit())
            && let Some(k) = self.kept.get_mut(at)
            && k.label != Kept::NONE
        {
            let (label, id) = (k.label(), k.id);
            k.label = Kept::NONE;
            cx.count_label_read(label, id)?;
        }
        Ok(())
    }
}

impl State {
    /// Counts one iteration of a loop and runs the status check every
    /// [`CHECK_EVERY`] iterations. The bytes an iteration walks are counted
    /// apart ([`Cx::walked`]).
    ///
    /// # Errors
    ///
    /// The status check's error.
    pub(crate) fn tick(&mut self) -> Result<(), Error> {
        self.iterations += 1;
        if self.iterations.is_multiple_of(CHECK_EVERY)
            && let Some(c) = &self.check
        {
            c(self.iterations)?;
        }
        Ok(())
    }

    /// Runs the status check now: before a step that takes long whatever its
    /// place in the loop.
    ///
    /// # Errors
    ///
    /// The status check's error.
    pub(crate) fn check_now(&self) -> Result<(), Error> {
        self.check.as_ref().map_or(Ok(()), |c| c(self.iterations))
    }

    /// The argument row: the innermost `Apply`'s, or a row of NULLs.
    pub(crate) fn argument(&self) -> Vec<Value> {
        self.args
            .last()
            .cloned()
            .unwrap_or_else(|| vec![Value::Null; self.width])
    }
}

/// What an operator runs with: the transaction and the statement's state.
pub(crate) struct Cx<'a> {
    pub(crate) tx: &'a mut Transaction,
    pub(crate) st: &'a mut State,
}

/// A pull-based operator (module documentation).
///
/// **Stack.** A call takes a frame per level of the plan, which may have
/// [`crate::query::plan::MAX_PLAN_DEPTH`] levels, so `next_batch` keeps its
/// frame small: an operator with a lot of state pulls its first batch in
/// `next_batch` and works in functions that are never inlined. A blocking
/// operator pulls the rest of its input from such a function: the blocking
/// operators below it, already run, end the recursion there.
pub(crate) trait Operator: Send {
    /// The next batch, `None` when exhausted. A returned batch is never
    /// empty.
    ///
    /// # Errors
    ///
    /// The statement's errors. An operator that holds good rows when it meets
    /// the error of a row returns them first ([`deferred`]). After an error
    /// only `reset` may be called.
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<Option<Batch>, Error>;

    /// Starts again from the beginning, with the current argument row.
    fn reset(&mut self);

    /// Moves its inputs to `out` ([`take`]); the operator is then only
    /// dropped ([`Tree`]).
    fn take_inputs(&mut self, out: &mut Vec<Box<dyn Operator>>);

    /// The most bytes the operator has reserved at once (blocking
    /// operators; PROFILE).
    fn held(&self) -> u64 {
        0
    }
}

/// What [`take`] leaves in the place of an input.
struct Taken;

impl Operator for Taken {
    fn next_batch(&mut self, _: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        Ok(None)
    }

    fn reset(&mut self) {}

    fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
}

/// Takes the operator out of `input` ([`Operator::take_inputs`]).
pub(crate) fn take(input: &mut Box<dyn Operator>) -> Box<dyn Operator> {
    // `Taken` has no size: its box allocates nothing.
    std::mem::replace(input, Box::new(Taken))
}

/// An operator tree, dropped without recursion: a result stream may be
/// dropped before its end on any thread of the application, whose stack may
/// be too small for a frame per level.
pub(crate) struct Tree(pub(crate) Box<dyn Operator>);

impl Drop for Tree {
    fn drop(&mut self) {
        let mut rest = vec![take(&mut self.0)];
        while let Some(mut op) = rest.pop() {
            op.take_inputs(&mut rest);
        }
    }
}

/// The memory a blocking operator holds, reserved in chunks (module
/// documentation).
#[derive(Debug, Default)]
pub(crate) struct Held {
    res: Option<Reservation>,
    /// The transaction's operator counter its reservation is added to
    /// (the memory limit, rmp #49).
    counted: Option<crate::sync::Arc<crate::sync::atomic::AtomicU64>>,
    used: u64,
    /// The most bytes reserved at once (PROFILE's peak memory).
    peak: u64,
}

impl Held {
    /// Records `bytes` more held, reserving when the reservation no longer
    /// covers them.
    ///
    /// A refusal of the pool first merges the transaction's read
    /// intervals (rmp #156, [`crate::tx::Transaction::reserve_merging_reads`]),
    /// and one of the memory limit first writes the transaction's write set
    /// out (rmp #455, [`crate::tx::Transaction::make_room`]): rows held here
    /// have no spill to fall back on.
    ///
    /// # Errors
    ///
    /// 51N72 when the memory cap refuses the reservation after the merges;
    /// 51N73 when the memory limit refuses it after the spill.
    pub(crate) fn grow(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<(), Error> {
        let grown = match self.grow_in(cx.tx, bytes) {
            Err(e) if is_refusal(&e) && cx.drop_elements() => self.grow_in(cx.tx, bytes),
            r => r,
        };
        if grown? {
            cx.st.peak_memory = cx.st.peak_memory.max(cx.tx.memory_held());
        }
        Ok(())
    }

    /// [`Held::grow`] for a holder that is no operator of a statement.
    /// Returns whether it reserved.
    ///
    /// # Errors
    ///
    /// As [`Held::grow`].
    pub(crate) fn grow_in(&mut self, tx: &mut Transaction, bytes: u64) -> Result<bool, Error> {
        // Saturating: a sum past `u64` is refused below, where a wrapped one
        // would be granted (rmp #416).
        let used = self.used.saturating_add(bytes);
        let have = self.res.as_ref().map_or(0, Reservation::bytes);
        if used > have {
            let need = (used - have).max(CHUNK);
            tx.make_room(need)?;
            let r = tx.reserve_merging_reads(need)?;
            // Only now: a holder that makes room asks for the same bytes again.
            self.used = used;
            let c = self
                .counted
                .get_or_insert_with(|| tx.operator_bytes.clone());
            c.fetch_add(need, crate::sync::atomic::Ordering::Relaxed);
            match &mut self.res {
                Some(h) => h.absorb(r),
                None => self.res = Some(r),
            }
            self.peak = self
                .peak
                .max(self.res.as_ref().map_or(0, Reservation::bytes));
            return Ok(true);
        }
        self.used = used;
        Ok(false)
    }

    /// The most bytes reserved at once.
    pub(crate) fn peak(&self) -> u64 {
        self.peak
    }

    /// The bytes reserved now.
    pub(crate) fn reserved(&self) -> u64 {
        self.res.as_ref().map_or(0, Reservation::bytes)
    }

    /// The bytes recorded as held ([`Held::grow`]).
    pub(crate) fn used(&self) -> u64 {
        self.used
    }

    /// Keeps `bytes` held and releases the rest of the reservation, so an
    /// algorithm run hands its rows' share over without reserving it twice
    /// (rmp #64).
    pub(crate) fn shrink_to(&mut self, bytes: u64) {
        if let Some(r) = &mut self.res {
            let extra = r.bytes().saturating_sub(bytes);
            r.shrink(extra);
            if let Some(c) = &self.counted {
                c.fetch_sub(extra, crate::sync::atomic::Ordering::Relaxed);
            }
        }
        self.used = self.used.min(bytes);
    }

    /// Releases everything.
    pub(crate) fn release(&mut self) {
        if let (Some(r), Some(c)) = (self.res.take(), &self.counted) {
            c.fetch_sub(r.bytes(), crate::sync::atomic::Ordering::Relaxed);
        }
        self.used = 0;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release();
    }
}

/// Whether `e` is a refusal of memory, by the cap or by the transaction's
/// limit.
fn is_refusal(e: &Error) -> bool {
    matches!(e.code(), "51N72" | "51N73")
}

/// The largest quota of an operator workspace: 64 MiB (TS-08 Quotas).
pub(crate) const MAX_QUOTA: u64 = 64 << 20;

/// The minimum workspace of a spilling operator: the sorter's minimum
/// (64 KiB) and one spill-file buffer (64 KiB), reserved at its first
/// spill (TS-20 Memory).
pub(crate) const MIN_WORKSPACE: u64 =
    crate::storage::sort::MIN_MEMORY + crate::storage::spill::WRITE_BUFFER as u64;

/// The memory of a spillable operator (design Q1 of M-S8Q, rmp #86;
/// TS-20 Memory): a reservation from the accountant, charged to the
/// transaction's memory limit, that grows in chunks of [`CHUNK`] bytes up
/// to the operator quota Q_op = min(64 MiB, cap / 16, limit / 16), the
/// last term only with a transaction memory limit. Unlike [`Held`], a
/// refused growth does not fail the statement: [`Workspace::try_grow`]
/// returns `false` past Q_op, when the cap refuses (51N72) and when the
/// transaction's memory limit refuses (51N73), and the operator spills.
/// Only [`Workspace::must_grow`], the operator's minimum, fails. The
/// spill primitives ([`crate::storage::sort::Sorter`],
/// [`crate::storage::spill::RowSpool`],
/// [`crate::storage::spill::SpillMap`]) ask it through
/// [`Workspace::budget`].
#[derive(Debug, Default)]
pub(crate) struct Workspace {
    res: Option<Reservation>,
    /// The transaction's operator counter its reservation is added to
    /// (the memory limit, rmp #49).
    counted: Option<crate::sync::Arc<crate::sync::atomic::AtomicU64>>,
    /// Bytes granted to the operator's buffers.
    used: u64,
    /// The most bytes reserved at once (PROFILE's peak memory).
    peak: u64,
    /// The share of the operator quota this workspace may use: one
    /// `parts`-th (0 and 1 mean all of it).
    parts: u64,
}

impl Workspace {
    /// A workspace limited to one `parts`-th of the operator quota, for an
    /// operator that keeps several sorters alive at once (TS-20 Memory:
    /// two sorters take half of the quota each).
    pub(crate) fn part(parts: u64) -> Workspace {
        Workspace {
            res: None,
            counted: None,
            used: 0,
            peak: 0,
            parts,
        }
    }

    /// The operator quota of the database of `cx`: min(64 MiB, cap / 16),
    /// and at most a sixteenth of the transaction's memory limit when it
    /// has one (rmp #89, #90: an operator that grew to the limit would
    /// leave nothing to the transaction's reservations that cannot spill,
    /// such as its cursors); or the tests' override.
    pub(crate) fn quota(cx: &Cx<'_>) -> u64 {
        let core = cx.tx.engine().core();
        #[cfg(test)]
        if let Some(q) = *core
            .spill_quota_override
            .lock()
            .unwrap_or_else(crate::sync::PoisonError::into_inner)
        {
            return q;
        }
        let q = (core.accountant.cap() / 16).min(MAX_QUOTA);
        cx.tx.memory_limit.map_or(q, |l| q.min(l / 16))
    }

    /// Bytes reserved now.
    pub(crate) fn reserved(&self) -> u64 {
        self.res.as_ref().map_or(0, Reservation::bytes)
    }

    /// Bytes granted to the operator's buffers.
    pub(crate) fn used(&self) -> u64 {
        self.used
    }

    /// The most bytes reserved at once.
    pub(crate) fn peak(&self) -> u64 {
        self.peak
    }

    /// Reserves `need` more: first against the transaction's memory limit,
    /// then from the pool, which evicts before it refuses. With
    /// `last_resort`, a refusal of the pool first merges the transaction's
    /// read intervals and tries again (rmp #156), and one of the memory
    /// limit first writes the transaction's write set out (rmp #455):
    /// [`Workspace::must_grow`] has no spill to fall back on, while
    /// [`Workspace::try_grow`] spills instead, which keeps the read set
    /// exact and the write set in memory.
    ///
    /// Before them, a refusal takes back what the statement's rows in flight no
    /// longer use ([`Cx::trim`]): a row read back from a spill is charged
    /// there while it is decoded and here once it is kept, and both would
    /// count at once. Only [`Workspace::must_grow`] takes it: the next rows
    /// need it again and cannot spill, so an operator that can must leave it
    /// to them.
    fn reserve(
        &mut self,
        cx: &mut Cx<'_>,
        need: u64,
        last_resort: bool,
    ) -> Result<(), StorageError> {
        if last_resort {
            if cx.tx.check_memory(need).is_err() {
                cx.trim();
            }
            cx.tx.make_room(need)?;
        }
        cx.tx.check_memory(need)?;
        let r = match cx.tx.engine().core().pool.reserve(need) {
            Err(StorageError::MemoryLimit { .. }) if last_resort => {
                cx.trim();
                cx.tx.reserve_merging_reads(need)?
            }
            r => r?,
        };
        let c = self
            .counted
            .get_or_insert_with(|| cx.tx.operator_bytes.clone());
        c.fetch_add(need, crate::sync::atomic::Ordering::Relaxed);
        match &mut self.res {
            Some(h) => h.absorb(r),
            None => self.res = Some(r),
        }
        self.peak = self.peak.max(self.reserved());
        cx.st.peak_memory = cx.st.peak_memory.max(cx.tx.memory_held());
        Ok(())
    }

    /// Grants `bytes` more to the operator, reserving the larger of the
    /// shortfall and [`CHUNK`] when the reservation does not cover them,
    /// never past the quota. Returns `false`, holding what it held, past
    /// the quota or when the cap or the transaction's memory limit refuses:
    /// the operator then spills.
    ///
    /// # Errors
    ///
    /// Errors of the pool other than a refusal: an unusable database, an
    /// I/O error while it freed a slot.
    pub(crate) fn try_grow(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<bool, Error> {
        let Some(want) = self.used.checked_add(bytes) else {
            return Ok(false);
        };
        let have = self.reserved();
        if want <= have {
            self.used = want;
            return Ok(true);
        }
        let quota = Workspace::quota(cx) / self.parts.max(1);
        if want > quota {
            return Ok(false);
        }
        let need = (want - have).max(CHUNK).min(quota - have);
        let mut r = self.reserve(cx, need, false);
        if r.is_err() && cx.drop_elements() {
            r = self.reserve(cx, need, false);
        }
        match r {
            Ok(()) => {
                self.used = want;
                Ok(true)
            }
            Err(StorageError::MemoryLimit { .. } | StorageError::TransactionMemoryLimit { .. }) => {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Grants `bytes` more that the operator cannot work without, past the
    /// quota; the reservation is at least [`MIN_WORKSPACE`] afterwards.
    ///
    /// # Errors
    ///
    /// 51N73 when the transaction's memory limit refuses, 51N72 when the
    /// cap refuses after the transaction's read intervals were merged (rmp
    /// #156; FR-LIM-001); as [`Workspace::try_grow`].
    pub(crate) fn must_grow(&mut self, cx: &mut Cx<'_>, bytes: u64) -> Result<(), Error> {
        let want = self
            .used
            .checked_add(bytes)
            .ok_or(StorageError::MemoryLimit { requested: bytes })?;
        let target = want.max(MIN_WORKSPACE);
        let have = self.reserved();
        if target > have {
            self.reserve(cx, target - have, true)?;
        }
        self.used = want;
        Ok(())
    }

    /// Takes back `bytes` granted earlier, keeping the reservation: an
    /// operator that freed rows makes room for others (the bounded heap of
    /// `Top`, rmp #164).
    pub(crate) fn give_back(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
    }

    /// Keeps at most `bytes` of what was granted and reserved: for an operator
    /// whose buffers no longer need more.
    pub(crate) fn shrink_to(&mut self, bytes: u64) {
        self.used = self.used.min(bytes);
        self.trim();
    }

    /// Gives back what the reservation holds past the bytes granted: for an
    /// operator that is about to need the memory elsewhere.
    pub(crate) fn trim(&mut self) {
        let Some(r) = &mut self.res else {
            return;
        };
        let extra = r.bytes().saturating_sub(self.used);
        r.shrink(extra);
        if let Some(c) = &self.counted {
            c.fetch_sub(extra, crate::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The workspace as the budget of a spill primitive, with the
    /// statement's status check as its tick.
    pub(crate) fn budget<'w, 'c, 'a>(
        &'w mut self,
        cx: &'c mut Cx<'a>,
    ) -> WorkspaceBudget<'w, 'c, 'a> {
        WorkspaceBudget { ws: self, cx }
    }

    /// Releases everything.
    pub(crate) fn release(&mut self) {
        if let (Some(r), Some(c)) = (self.res.take(), &self.counted) {
            c.fetch_sub(r.bytes(), crate::sync::atomic::Ordering::Relaxed);
        }
        self.used = 0;
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.release();
    }
}

/// A [`Workspace`] lent to a spill primitive with the statement it serves
/// ([`Workspace::budget`]).
pub(crate) struct WorkspaceBudget<'w, 'c, 'a> {
    ws: &'w mut Workspace,
    cx: &'c mut Cx<'a>,
}

impl crate::storage::spill::Budget for WorkspaceBudget<'_, '_, '_> {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool, Error> {
        self.ws.try_grow(self.cx, bytes)
    }

    fn must_grow(&mut self, bytes: u64) -> Result<(), Error> {
        self.ws.must_grow(self.cx, bytes)
    }

    fn tick(&mut self) -> Result<(), Error> {
        self.cx.st.tick()
    }

    fn walked(&mut self, bytes: u64) -> Result<(), Error> {
        self.cx.walked(bytes)
    }
}

impl Cx<'_> {
    /// Pushes a copy of `row` as the argument row of a subquery, in an
    /// emptied row of an earlier one when there is one.
    ///
    /// PERF: an `EXISTS` or value query runs once per row of its operator;
    /// its argument row allocated each time (rmp #221).
    ///
    /// Returns its place, for [`Cx::pop_arg`].
    fn push_arg(&mut self, row: &[Value]) -> usize {
        let mut a = self.st.spare_args.pop().unwrap_or_default();
        a.extend_from_slice(row);
        self.push_row(a)
    }

    /// Pops the argument row [`Cx::push_arg`] pushed at `at` and keeps it,
    /// emptied.
    fn pop_arg(&mut self, at: usize) {
        if let Some(mut a) = self.pop_row(at) {
            a.clear();
            self.st.spare_args.push(a);
        }
    }

    /// Whether less than half of the memory cap, or of the transaction's memory
    /// limit, is left for the operators still to run.
    fn memory_is_short(&self) -> bool {
        let pool = &self.tx.engine().core().pool;
        !pool.could_fit(self.tx.engine().core().accountant.cap() / 2)
            || self
                .tx
                .memory_limit
                .is_some_and(|l| self.tx.memory_held() > l / 2)
    }

    /// Empties the element cache, the adjacency and the label sets kept;
    /// whether that gave memory back.
    fn drop_elements(&mut self) -> bool {
        let edges = self.st.adjacency.empty();
        let labels = self.st.label_sets.empty();
        self.st.elements.as_mut().is_some_and(|c| c.empty()) || edges || labels
    }

    /// Puts back subplan `sub`, taken out to run, ready to run again. What it
    /// holds ends here, not at its next run: it may have stopped before its
    /// end, and the rest of the statement needs the memory (rmp #656).
    fn put_back(&mut self, sub: usize, mut op: Tree) {
        op.0.reset();
        self.st.subs[sub] = Some(op);
    }

    /// Pushes `row` as the argument row and returns its place.
    fn push_row(&mut self, row: Vec<Value>) -> usize {
        self.st.args.push(row);
        self.st.args.len() - 1
    }

    /// Pops the argument row at `at`, with every row above it: those of the
    /// `Apply` operators below that were stopped before their end, by a
    /// `LIMIT` or an `EXISTS` that had its answer (rmp #427).
    fn pop_row(&mut self, at: usize) -> Option<Vec<Value>> {
        self.st.args.truncate(at + 1);
        self.st.args.pop()
    }
}

impl Env for Cx<'_> {
    fn param(&self, i: usize) -> Value {
        self.st.params.get(i).cloned().unwrap_or(Value::Null)
    }

    fn property(&mut self, element: &Value, key: u64) -> Result<Value, Error> {
        let find = |props: &[(u64, Value)]| {
            props
                .iter()
                .find(|(k, _)| *k == key)
                .map_or(Value::Null, |(_, v)| v.clone())
        };
        // An element no graph of the statement holds: 22G11 if this
        // transaction deleted it, else its properties read as NULL.
        let v = self.with_record(element, |r| match r {
            ElementRecord::Node(n) => Some(n.property(key).ok_or(())),
            ElementRecord::Edge(e) => Some(Ok(find(&e.props))),
            ElementRecord::Missing => None,
        })?;
        match v {
            Some(Ok(v)) => {
                // A copy of the stored value.
                self.build(charge::shallow_bytes(&v))?;
                Ok(v)
            }
            // Bytes checked when the record was read: never reached.
            Some(Err(())) => Err(StorageError::Corruption("malformed node record".into()).into()),
            None => self.referent(element).map(|()| Value::Null),
        }
    }

    fn tokens(&mut self, element: &Value) -> Result<Vec<u64>, Error> {
        self.tokens_for(element, label_sets::NO_LABEL)
    }

    fn has_labels(&mut self, element: &Value, test: &LabelTest) -> Result<bool, Error> {
        let mut label = label_sets::NO_LABEL;
        if let Value::Node(id) = *element {
            match self.labels_in_sets(id, test)? {
                Ok(known) => return Ok(known),
                Err(l) => label = l,
            }
        }
        let tokens = self.tokens_for(element, label)?;
        Ok(test.matches(&tokens, self))
    }

    fn exists(&mut self, sub: usize, row: &[Value]) -> Result<bool, Error> {
        let mut op = self.st.subs[sub]
            .take()
            .ok_or_else(|| super::expr::internal("a subquery that runs inside itself"))?;
        let at = self.push_arg(row);
        let r = loop {
            match self.pull(&mut *op.0) {
                Ok(Some(b)) if !b.is_empty() => break Ok(true),
                Ok(Some(_)) => {}
                Ok(None) => break Ok(false),
                Err(e) => break Err(e),
            }
        };
        self.pop_arg(at);
        self.put_back(sub, op);
        if let (Some(p), Ok(found)) = (&mut self.st.profile, &r) {
            p.evaluated(sub, *found);
        }
        r
    }

    /// Runs the subplan with `row` as its argument row and reads `column`
    /// of its one row, as PostgreSQL runs an `EXPR_SUBLINK` subplan (R-PG
    /// @ `71e406c` `src/backend/executor/nodeSubplan.c` `ExecScanSubPlan`):
    /// no row is NULL, a second row fails. Re-run for every evaluation, as
    /// [`Env::exists`] is (rmp #198), except a subplan the planner marks
    /// uncorrelated ([`State::once`]): its first successful evaluation's
    /// value is kept and returned for every later row of the execution, as
    /// PostgreSQL runs an initplan once, when its value is first needed
    /// (rmp #227; R-PG @ `e4c395d` `nodeSubplan.c:1095-1138`). An error is
    /// not kept: the statement fails with it.
    fn value_query(&mut self, sub: usize, column: Slot, row: &[Value]) -> Result<Value, Error> {
        let once = self.st.once.get(sub).copied().unwrap_or(false);
        if once && let Some(Some(v)) = self.st.sub_values.get(sub) {
            return Ok(v.clone());
        }
        let mut op = self.st.subs[sub]
            .take()
            .ok_or_else(|| super::expr::internal("a subquery that runs inside itself"))?;
        let at = self.push_arg(row);
        let mut value: Option<Value> = None;
        let r = loop {
            match self.pull(&mut *op.0) {
                Ok(Some(b)) => {
                    if b.len() > 1 || (value.is_some() && !b.is_empty()) {
                        break Err(Error::new(
                            codes::C22000,
                            "data exception: a value query expression returned more than one row",
                        ));
                    }
                    if let Some(r) = b.rows().next() {
                        let v = r.get(column).cloned().unwrap_or(Value::Null);
                        // The value outlives the batch that is charged for
                        // it: the caller holds it from here on, or, kept for
                        // later rows, the statement.
                        if b.charges.has_values() {
                            let bytes = value_bytes(&v) as u64;
                            let r = if once {
                                self.keep(bytes)
                            } else {
                                self.build(bytes)
                            };
                            if let Err(e) = r {
                                break Err(e);
                            }
                        }
                        value = Some(v);
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        self.pop_arg(at);
        self.put_back(sub, op);
        r?;
        if let Some(p) = &mut self.st.profile {
            p.evaluated(sub, value.is_some());
        }
        let value = value.unwrap_or(Value::Null);
        if once && let Some(slot) = self.st.sub_values.get_mut(sub) {
            *slot = Some(value.clone());
        }
        Ok(value)
    }

    fn table_query(
        &mut self,
        sub: usize,
        columns: &table::Columns,
        row: &[Value],
    ) -> Result<Value, Error> {
        self.table_of(sub, columns, row)
    }

    fn change_table(
        &mut self,
        t: &Arc<Table>,
        change: &mut crate::query::expr::RowChange<'_>,
    ) -> Result<Arc<Table>, Error> {
        let mut rows = table::Reader::new(t.clone(), self)?;
        let mut out = table::Builder::new(t.columns().into());
        loop {
            let mark = self.mark();
            let Some(mut row) = rows.row(self)? else {
                return out.finish(self);
            };
            change(&mut row, self)?;
            out.push(&row, self)?;
            drop(row);
            self.forget(mark);
        }
    }

    fn constant(&self, slot: Slot) -> Result<Value, Error> {
        self.st
            .constants
            .iter()
            .find(|c| c.0 == slot)
            .and_then(|c| Some(c.1.upgrade()?.1.clone()))
            .ok_or_else(|| super::expr::internal("a binding variable read before its definition"))
    }

    fn graph_type(&mut self, id: u64) -> Result<Option<GraphType>, Error> {
        graph_type_of(self.tx, id)
    }

    fn named_graph(&mut self, path: &[Box<str>]) -> Result<u64, Error> {
        let names: Vec<&str> = path.iter().map(|s| &**s).collect();
        match self.tx.resolve(&names)? {
            Some(o) if o.kind == Kind::Graph => Ok(o.id),
            _ => Err(super::binder::invalid_reference(&format!(
                "no graph at /{}",
                names.join("/")
            ))),
        }
    }

    fn now(&self) -> jiff::Timestamp {
        self.st.now
    }

    fn zone(&self) -> Option<&crate::types::temporal::Zone> {
        Some(&self.st.session.zone)
    }

    fn warn(&mut self, status: GqlStatus) {
        self.st.warn(status);
    }

    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        self.build(bytes)
    }

    fn uncharge(&mut self, bytes: u64) {
        let b = &mut self.st.ledger.built;
        *b = b.saturating_sub(bytes);
    }

    fn walk(&mut self, bytes: u64) -> Result<(), Error> {
        self.walked(bytes)
    }

    fn check_size(&self, bytes: u64) -> Result<(), Error> {
        self.within_memory(bytes)
    }

    fn principal(&self) -> &str {
        &self.st.session.principal
    }

    fn token(&self, kind: crate::catalog::TokenKind, name: &str) -> Option<u64> {
        self.tx.engine().token_id(kind, name)
    }

    fn live(&mut self, element: &Value) -> Result<(), Error> {
        self.referent(element)
    }

    fn is_in(&mut self, element: &Value, graph: usize) -> Result<bool, Error> {
        if self.st.graphs.len() == 1 {
            return self.with_record(element, |r| !matches!(r, ElementRecord::Missing));
        }
        let g = self.st.graph(graph)?;
        Ok(match *element {
            Value::Node(id) => self.tx.node_bytes(&g, id)?.is_some(),
            Value::Edge(id) => self.tx.edge(&g, id)?.is_some(),
            _ => false,
        })
    }

    fn endpoints(&mut self, edge: &Value) -> Result<Option<(u64, u64)>, Error> {
        self.with_record(edge, |r| match r {
            ElementRecord::Edge(e) => Some((e.src, e.dst)),
            _ => None,
        })
    }
    fn is_directed(&mut self, edge: &Value) -> Result<bool, Error> {
        self.with_record(edge, |r| match r {
            ElementRecord::Edge(e) => e.directed,
            _ => false,
        })
    }
}

impl Cx<'_> {
    /// Fails with 22G11, "reference value, referent deleted", when
    /// `element` is a node or edge that this transaction deleted in a graph
    /// of the statement: a statement that reads or writes an element after
    /// a `DELETE` of it (gql-compat `condition/22g11/property-of-a-node-just-deleted`,
    /// ISO subclauses 13.5 and 20.11), or when no graph of the statement
    /// holds it any more, after the statement dropped one: an element does
    /// not say which graph it was in.
    ///
    /// # Errors
    ///
    /// As above; errors of [`Transaction::deleted_here`].
    pub(crate) fn referent(&mut self, element: &Value) -> Result<(), Error> {
        let (node, id) = match *element {
            Value::Node(id) => (true, id),
            Value::Edge(id) => (false, id),
            _ => return Ok(()),
        };
        let mut gone = false;
        let mut held = false;
        for g in self.st.graphs.iter().flatten() {
            gone = gone || self.tx.deleted_here(g, node, id)?;
            held = held
                || self.st.dropped
                    && if node {
                        self.tx.node_bytes(g, id)?.is_some()
                    } else {
                        self.tx.edge(g, id)?.is_some()
                    };
        }
        gone = gone || self.st.dropped && !held;
        if gone {
            return Err(Error::new(
                codes::C22G11,
                format!(
                    "reference value, referent deleted: the {} was deleted",
                    if node { "node" } else { "edge" }
                ),
            ));
        }
        Ok(())
    }

    /// The tokens of `element` ([`Env::tokens`]), read for a test of `label` or
    /// for anything else.
    fn tokens_for(&mut self, element: &Value, label: u64) -> Result<Vec<u64>, Error> {
        let t = self.with_record_for(element, label, |r| match r {
            ElementRecord::Node(n) => Some(n.labels()),
            ElementRecord::Edge(e) => Some(Ok(vec![e.ty])),
            ElementRecord::Missing => None,
        })?;
        match t {
            Some(t) => Ok(t?),
            None => self.referent(element).map(|()| Vec::new()),
        }
    }

    /// [`Cx::with_record_for`] anything but a label test.
    fn with_record<R>(
        &mut self,
        element: &Value,
        f: impl FnOnce(&ElementRecord) -> R,
    ) -> Result<R, Error> {
        self.with_record_for(element, label_sets::NO_LABEL, f)
    }

    /// Reads the record of `element` from the first graph of the statement
    /// that holds it and applies `f` to it; through the element cache when
    /// the statement has one. A value that is not an element is
    /// [`ElementRecord::Missing`]. `label`: the label the record is read to
    /// test, [`label_sets::NO_LABEL`] for any other reading.
    fn with_record_for<R>(
        &mut self,
        element: &Value,
        label: u64,
        f: impl FnOnce(&ElementRecord) -> R,
    ) -> Result<R, Error> {
        let (node, id) = match *element {
            Value::Node(id) => (true, id),
            Value::Edge(id) => (false, id),
            _ => return Ok(f(&ElementRecord::Missing)),
        };
        if let Some(rec) = self
            .st
            .elements
            .as_mut()
            .and_then(|c| c.get(node, id, label))
        {
            return Ok(f(rec));
        }
        let mut rec = ElementRecord::Missing;
        for i in 0..self.st.graphs.len() {
            let Some(g) = &self.st.graphs[i] else {
                continue;
            };
            if node {
                if let Some(n) = self.tx.node_bytes(g, id)? {
                    rec = ElementRecord::Node(n);
                    break;
                }
            } else if let Some(e) = self.tx.edge(g, id)? {
                rec = ElementRecord::Edge(e);
                break;
            }
        }
        self.walked(ElementCache::record_bytes(&rec) as u64)?;
        let out = f(&rec);
        // Taken out of the state while it charges the workspace, which
        // needs the whole context.
        if let Some(mut c) = self.st.elements.take() {
            let r = c.insert(self, node, id, rec, label);
            self.st.elements = Some(c);
            r?;
        }
        Ok(out)
    }
}

/// The parameters of a statement, by name.
pub(crate) type Params = BTreeMap<String, Value>;

/// The transaction and session commands of a program, for the session of
/// rmp #47, which acts on them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Control {
    pub(crate) session: Vec<SessionCmd>,
    pub(crate) start: Option<AccessMode>,
    pub(crate) end: Option<EndTransaction>,
    pub(crate) close: bool,
    /// What the program does, for the diagnostic records (GA08).
    pub(crate) operation: Operation,
    /// The path of the schema of the statement's `AT` clause.
    pub(crate) schema: Option<Arc<str>>,
}

/// A running statement: owned and `Send` (module documentation).
pub(crate) struct Cursor {
    root: Tree,
    st: State,
    plan: std::sync::Arc<Plan>,
    columns: Vec<(Box<str>, Slot)>,
    kind: StatementKind,
    catalog: bool,
    control: Control,
    done: bool,
    /// The statement's identifier, the thread's statement mark while it
    /// runs (TS-08 Reuse accounting).
    statement: u64,
    /// The record of the statement for a comparison with Neo4j (rmp #470).
    #[cfg(test)]
    recording: Option<Box<crate::test_support::record::Recording>>,
}

impl std::fmt::Debug for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cursor")
            .field("columns", &self.columns)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

/// Aborts `tx` because the statement failed with `e`, and returns `e`.
fn fail(tx: &mut Transaction, e: Error) -> Error {
    tx.fail_active();
    e
}

impl Cursor {
    /// The result column names.
    pub(crate) fn columns(&self) -> Vec<&str> {
        self.columns.iter().map(|(n, _)| &**n).collect()
    }

    /// Read, write, both, or catalog (`None` for a catalog statement).
    pub(crate) fn kind(&self) -> StatementKind {
        self.kind
    }

    /// The program's session and transaction commands.
    pub(crate) fn control(&self) -> &Control {
        &self.control
    }

    /// Installs the status check (rmp #49).
    pub(crate) fn set_check(&mut self, check: Check) {
        self.st.check = Some(check);
    }

    /// Every authorisation request the statement's plan can perform
    /// (TS-23), asked before its first batch.
    ///
    /// # Errors
    ///
    /// Storage errors of the catalog reads.
    pub(crate) fn requests(
        &self,
        tx: &mut Transaction,
    ) -> Result<Vec<crate::auth::Request>, Error> {
        crate::auth::requests(
            &self.plan,
            &self.st.graph_ids,
            &self.st.params,
            tx,
            &self.st.session.principal,
        )
    }

    /// Asks the application for the graph types that the statement's external
    /// object references mean (GH01), once each. Call it after every request
    /// of [`Cursor::requests`] was allowed and before the first batch, when
    /// the statement holds no lock.
    ///
    /// # Errors
    ///
    /// 42002 if the application gives none; the error of its resolver; the
    /// code of what is wrong in the text it gives; 25N14 for a stop.
    pub(crate) fn resolve(&mut self, tx: &mut Transaction) -> Result<(), Error> {
        for uri in self.plan.external_types() {
            if self.st.external.contains_key(uri) {
                continue;
            }
            let session = &self.st.session;
            let text = match &session.procs.host {
                Some(h) => h.graph_type(&session.principal, uri, tx.engine().status())?,
                None => None,
            };
            let text = text.ok_or_else(no_external)?;
            let t = super::binder::bind_external(&text, tx, session).map_err(|e| {
                Error::new(
                    e.status(),
                    "the text that an external object reference means is not a valid graph type \
                     specification",
                )
                .caused_by(e)
            })?;
            self.st.external.insert(uri.into(), t);
        }
        Ok(())
    }

    /// Whether the statement is catalog-modifying.
    pub(crate) fn is_catalog(&self) -> bool {
        self.catalog
    }

    /// The most bytes the transaction held when one of the statement's
    /// operators reserved memory.
    pub(crate) fn peak_memory(&self) -> u64 {
        self.st.peak_memory
    }

    /// Loop iterations counted so far (cancellation checks, rmp #49).
    #[cfg(test)]
    pub(crate) fn iterations(&self) -> usize {
        self.st.iterations
    }

    /// The graphs the statement names.
    pub(crate) fn graphs(&self) -> &[Option<Graph>] {
        &self.st.graphs
    }

    /// The warnings the statement raised, each once, in the order in which it
    /// first raised them.
    pub(crate) fn warnings(&self) -> &[GqlStatus] {
        &self.st.warnings
    }

    /// The statement's write counters.
    pub(crate) fn counters(&self) -> Counters {
        self.st.counters
    }

    /// Rows produced by its scans and seeks so far.
    #[cfg(test)]
    pub(crate) fn scan_rows(&self) -> u64 {
        self.st.scan_rows
    }

    /// Calls of the closed-graph-type check so far.
    #[cfg(test)]
    pub(crate) fn type_checks(&self) -> u64 {
        self.st.type_checks
    }

    /// Runs a program of session commands to its end, and returns the values
    /// of the session parameters it sets, its one row. The program has no
    /// result. Any failure aborts `tx`.
    ///
    /// # Errors
    ///
    /// As [`Cursor::next_batch`].
    pub(crate) fn session_values(&mut self, tx: &mut Transaction) -> Result<Vec<Value>, Error> {
        let mut row = Vec::new();
        while let Some(b) = self.next_batch(tx)? {
            if let Some(r) = b.rows().next() {
                row = r.to_vec();
            }
        }
        self.columns.clear();
        Ok(row)
    }

    /// The next batch of result rows, each with one value per column; `None`
    /// when the statement is done. Any failure aborts `tx`.
    ///
    /// # Errors
    ///
    /// The statement's errors; 25N05 once `tx` is aborted.
    pub(crate) fn next_batch(&mut self, tx: &mut Transaction) -> Result<Option<Batch>, Error> {
        if self.done {
            return Ok(None);
        }
        if let Some(c) = &self.st.check
            && let Err(e) = c(self.st.iterations)
        {
            self.done = true;
            return Err(fail(tx, e));
        }
        let _statement = counters::enter_statement(self.statement);
        let mut cx = Cx {
            tx,
            st: &mut self.st,
        };
        match cx.pull(&mut *self.root.0) {
            Ok(Some(b)) => {
                let mut out = Batch::new(self.columns.len());
                out.inherit(&b);
                for row in b.rows() {
                    let r: Vec<Value> = self.columns.iter().map(|(_, s)| row[*s].clone()).collect();
                    out.push_owned(r);
                }
                #[cfg(test)]
                if let Some(r) = &mut self.recording {
                    r.rows(out.rows());
                }
                Ok(Some(out))
            }
            Ok(None) => {
                self.done = true;
                #[cfg(test)]
                if let Some(r) = self.recording.take() {
                    let wrote = self.kind != StatementKind::Read;
                    r.finish(tx, &self.columns(), self.st.counters, wrote);
                }
                Ok(None)
            }
            Err(e) => {
                self.done = true;
                #[cfg(test)]
                if let Some(r) = self.recording.take() {
                    r.failed(&e);
                }
                Err(fail(cx.tx, e))
            }
        }
    }

    /// The profiled plan, once the statement is done (PROFILE only).
    pub(crate) fn profile(&self) -> Option<Description> {
        let p = self.st.profile.as_ref()?;
        Some(self.plan.describe_measured(Some(p.measured())))
    }

    /// The plan descriptions of the statement's `EXISTS` subplans with
    /// their measured counters, by index (tests); PROFILE only.
    #[cfg(test)]
    pub(crate) fn sub_profiles(&self) -> Option<Vec<Description>> {
        fn walk(d: &Description, out: &mut Vec<(String, Description)>) {
            for c in &d.children {
                if c.name == plan::SUBPLAN
                    && let Some(root) = c.children.first()
                {
                    out.push((c.details.clone(), root.clone()));
                }
                walk(c, out);
            }
        }
        let mut subs = Vec::new();
        walk(&self.profile()?, &mut subs);
        subs.sort_by_key(|(details, _)| {
            details
                .trim_start_matches("Exists(")
                .trim_start_matches("Value(")
                .trim_end_matches(')')
                .parse::<usize>()
                .unwrap_or(usize::MAX)
        });
        Some(subs.into_iter().map(|(_, d)| d).collect())
    }

    /// The highest number of operators running at once (NFR-PERF-007);
    /// PROFILE only.
    #[cfg(test)]
    pub(crate) fn max_running(&self) -> Option<usize> {
        self.st.profile.as_ref().map(profile::Profiler::max_running)
    }
}

/// A statement parsed, bound and planned.
pub(crate) struct Prepared {
    plan: std::sync::Arc<Plan>,
    params: Vec<Value>,
    graph_ids: Vec<u64>,
    columns: Vec<(Box<str>, Slot)>,
    kind: StatementKind,
    /// Whether the statement is catalog-modifying.
    catalog: bool,
    control: Control,
}

fn prepare(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> Result<Prepared, Error> {
    Ok(compile(text, tx, session, params)?.0)
}

/// A query statement the plan cache keeps (rmp #220): what [`Prepared`]
/// holds that does not depend on the parameter values.
pub(crate) struct Compiled {
    plan: std::sync::Arc<Plan>,
    param_names: Vec<Box<str>>,
    graph_ids: Vec<u64>,
    columns: Vec<(Box<str>, Slot)>,
    kind: StatementKind,
    control: Control,
}

/// Checks the parameters of a request where they enter the engine: the
/// limits of a value ([`limits`]) and the shape of a path (rmp #411, #422).
///
/// # Errors
///
/// 22N11, "invalid argument", naming the parameter, never its value.
fn check_params(params: &Params) -> Result<(), Error> {
    for (name, v) in params {
        limits::enter(v, limits::MAX_BYTES)
            .map_err(|r| refused(&format!("the parameter ${name}"), r))?;
    }
    Ok(())
}

/// The error of a value `what` that passes a limit of [`limits`].
pub(crate) fn refused(what: &str, r: Refused) -> Error {
    let why = match r {
        Refused::Depth => format!("nests more than {} levels deep", limits::MAX_DEPTH),
        Refused::Bytes => format!("is larger than {} bytes", limits::MAX_BYTES),
        Refused::Path => "holds a path that does not alternate nodes and edges from a node to a \
                          node"
            .to_owned(),
        Refused::Field => "holds a record with two fields of one name".to_owned(),
    };
    Error::new(codes::C22N11, format!("invalid argument: {what} {why}"))
}

/// The values of parameters `names` from `params`, or else those of `session`.
///
/// # Errors
///
/// 42002, with the cause 42N81, for a parameter not given.
fn param_values(
    names: &[Box<str>],
    params: &Params,
    session: &SessionCtx,
) -> Result<Vec<Value>, Error> {
    let mut values = Vec::with_capacity(names.len());
    for name in names {
        match params.get(&**name).or_else(|| session.params.get(name)) {
            Some(v) => values.push(v.clone()),
            None => return Err(not_given(name)),
        }
    }
    Ok(values)
}

/// The error of parameter `name`, which the request does not give.
pub(crate) fn not_given(name: &str) -> Error {
    Error::new(
        codes::C42002,
        format!("invalid reference: the parameter ${name} is not given"),
    )
    .caused_by(Error::new(
        codes::C42N81,
        format!("expected the parameter ${name}"),
    ))
}

/// [`prepare`] through the database's plan cache (TS-20 Plan cache; rmp
/// #220, [`super::cache`]): a usable entry gives the statement without
/// parsing, binding or planning, its compilation's reads recorded again;
/// otherwise the statement is compiled, and a query statement is kept.
fn prepare_cached(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> Result<Prepared, Error> {
    let Some(version) = super::cache::version(tx, session) else {
        return prepare(text, tx, session, params);
    };
    let scope = Scope::of(session);
    let found = tx.engine().core().plans.get(text, scope);
    if let Some(e) = found.filter(|e| e.version == version) {
        let c = &e.compiled;
        let values = param_values(&c.param_names, params, session);
        let fits = match &values {
            // A missing parameter fails as a compilation would, after
            // binding: the plan is not needed.
            Err(_) => true,
            Ok(v) => e.fits(v, tx.engine().core().catalog.stats().counts()),
        };
        if fits {
            tx.replay_reads(&e.reads)?;
            let values = values?;
            PlanCache::<Compiled>::count(tx, true);
            return Ok(Prepared {
                plan: c.plan.clone(),
                params: values,
                graph_ids: c.graph_ids.clone(),
                columns: c.columns.clone(),
                kind: c.kind,
                catalog: false,
                control: c.control.clone(),
            });
        }
    }
    PlanCache::<Compiled>::count(tx, false);
    tx.read_log = Some(Vec::new());
    let r = compile(text, tx, session, params);
    let reads = tx.read_log.take().unwrap_or_default();
    let (p, deps) = r?;
    if let Some((deps, param_names)) = deps
        && super::cache::version(tx, session) == Some(version)
    {
        let sniffed = deps
            .params
            .iter()
            .filter_map(|&i| p.params.get(i).map(|v| (i, v.clone())))
            .collect();
        let compiled = Compiled {
            plan: p.plan.clone(),
            param_names,
            graph_ids: p.graph_ids.clone(),
            columns: p.columns.clone(),
            kind: p.kind,
            control: p.control.clone(),
        };
        tx.engine().core().plans.insert(
            tx, text, scope, version, reads, sniffed, deps.stats, compiled,
        );
    }
    Ok(p)
}

/// The transaction start and end of `text`, and whether it closes the
/// session, if the plan cache holds it compiled in any session: what the
/// session reads before it chooses the statement's transaction, without
/// parsing it again (rmp #220). A program of session commands has no plan,
/// so the cache does not hold it.
pub(crate) fn cached_activity(
    engine: &crate::storage::engine::Engine,
    text: &str,
) -> Option<(Option<AccessMode>, Option<EndTransaction>, bool)> {
    engine.core().plans.any(text).map(|e| {
        let c = &e.compiled.control;
        (c.start, c.end, c.close || !c.session.is_empty())
    })
}

/// The heap bytes a compilation of `text` keeps ([`Prepared`]): what a
/// plan-cache entry holds besides its key and read intervals (tests: the
/// cache's memory estimate, rmp #220).
#[cfg(test)]
pub(crate) fn compiled_heap(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> u64 {
    let mut keep = None;
    let info = allocation_counter::measure(|| {
        keep = Some(prepare(text, tx, session, params).expect("compiles"));
    });
    drop(keep);
    info.bytes_current.max(0) as u64
}

/// What the plan cache keeps of a compiled query statement besides its
/// [`Prepared`]: its plan's dependencies and its parameter names.
type Cacheable = (PlanDeps, Vec<Box<str>>);

/// Parses, binds and plans `text`; for a query statement, also what its
/// plan depends on and its parameter names, for the plan cache.
fn compile(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> Result<(Prepared, Option<Cacheable>), Error> {
    let ast = super::parser::parse_request(text, tx.status())?;
    let program = bind(text, &ast, tx, session, params)?;
    let control = Control {
        session: program.session.clone(),
        start: program.start,
        end: program.end,
        close: program.close,
        operation: ast.operation(),
        schema: program.schema.clone(),
    };
    match program.body {
        None => Ok((
            Prepared {
                plan: std::sync::Arc::new(plan::plan_catalog(&[])),
                params: Vec::new(),
                graph_ids: Vec::new(),
                columns: Vec::new(),
                kind: StatementKind::Read,
                catalog: false,
                control,
            },
            None,
        )),
        Some(Body::Catalog(ops)) => Ok((
            Prepared {
                plan: std::sync::Arc::new(plan::plan_catalog(&ops)),
                params: Vec::new(),
                graph_ids: Vec::new(),
                columns: Vec::new(),
                kind: StatementKind::Write,
                catalog: true,
                control,
            },
            None,
        )),
        Some(Body::Query(mut q)) => {
            let values = param_values(&q.params, params, session)?;
            // PERF (rmp #685): the bound form ends here, so what outlives it moves.
            let slots = q.slots.iter_mut();
            let names = slots.map(|s| std::mem::take(&mut s.name)).collect();
            let (plan, deps) = plan::plan_with_deps(&q, names, tx, &values)?;
            Ok((
                Prepared {
                    plan: std::sync::Arc::new(plan),
                    params: values,
                    graph_ids: q.graphs,
                    columns: q.columns,
                    kind: q.kind,
                    catalog: false,
                    control,
                },
                // The commands of a session program are not cached: whether one
                // runs depends on the session's parameters.
                program.session.is_empty().then_some((deps, q.params)),
            ))
        }
    }
}

/// The closed graph type of graph `id`, `None` for an open graph.
pub(crate) fn graph_type_of(tx: &mut Transaction, id: u64) -> Result<Option<GraphType>, Error> {
    let Some(o) = tx.object(id)? else {
        return Ok(None);
    };
    let Definition::Graph(d) = o.definition else {
        return Ok(None);
    };
    if d.graph_type == 0 {
        return Ok(None);
    }
    match tx.object(d.graph_type)? {
        Some(t) if t.kind == Kind::GraphType => match t.definition {
            Definition::GraphType(bytes) => GraphType::decode(&bytes)
                .map(Some)
                .ok_or_else(|| StorageError::Corruption("malformed graph type".into()).into()),
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

/// The graph at `path` with its closed graph type; `None` twice if there is
/// none.
fn open_late(
    tx: &mut Transaction,
    path: &[Box<str>],
) -> Result<(Option<Graph>, Option<GraphType>), Error> {
    let names: Vec<&str> = path.iter().map(|s| &**s).collect();
    match tx.resolve(&names)?.filter(|o| o.kind == Kind::Graph) {
        None => Ok((None, None)),
        Some(o) => Ok((Some(tx.graph(o.id)?), graph_type_of(tx, o.id)?)),
    }
}

impl State {
    /// Graph `i` of the statement.
    ///
    /// # Errors
    ///
    /// 42002 for a late graph that is not in the catalog; 22G11 for a graph
    /// that the statement dropped.
    pub(crate) fn graph(&self, i: usize) -> Result<Graph, Error> {
        if let Some(g) = self.graphs[i] {
            return Ok(g);
        }
        Err(match late_index(self.graph_ids[i]) {
            Some(l) => super::binder::invalid_reference(&format!(
                "no graph at /{}",
                self.late[l].join("/")
            )),
            None => Error::new(
                codes::C22G11,
                "reference value, referent deleted: the graph was dropped",
            ),
        })
    }
}

impl Cx<'_> {
    /// Opens the graphs of the statement again, after a change of the
    /// catalog: a late graph is the one its path now names, and a graph that
    /// was dropped is closed, as its trees are gone.
    ///
    /// # Errors
    ///
    /// Storage errors.
    pub(crate) fn reopen_graphs(&mut self) -> Result<(), Error> {
        for i in 0..self.st.graphs.len() {
            let old = self.st.graphs[i].map(|g| g.id);
            match (late_index(self.st.graph_ids[i]), old) {
                (Some(l), _) => {
                    let (g, t) = open_late(self.tx, &self.st.late[l])?;
                    self.st.dropped |= old.is_some() && old != g.map(|g| g.id);
                    self.st.graphs[i] = g;
                    self.st.graph_types[i] = t;
                }
                (None, Some(id)) if self.tx.object(id)?.is_none() => {
                    self.st.graphs[i] = None;
                    self.st.graph_types[i] = None;
                    self.st.dropped = true;
                }
                (None, _) => {}
            }
        }
        Ok(())
    }
}

fn start(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
    profiling: bool,
) -> Result<Cursor, Error> {
    let statement = counters::statement_or_new();
    let _statement = counters::enter_statement(statement);
    check_params(params)?;
    let p = prepare_cached(text, tx, session, params)?;
    // PERF: the implicit transaction of a read statement can never write,
    // so it is never validated and its read set is dropped (FR-TX-010,
    // rmp #243): the statement's reads allocate no interval and reserve no
    // pool memory, which evicted cached pages (rmp #244).
    if tx.auto_commit && p.kind == StatementKind::Read && !p.catalog {
        tx.skip_read_set();
    }
    start_prepared(p, tx, session, profiling)
}

/// Whether the operators of a statement of `tx` are wrapped in
/// `AssertingOperator`s (tests: the engine's switch, [`asserting`]).
#[cfg(test)]
fn asserting_ops(tx: &Transaction) -> bool {
    tx.engine()
        .core()
        .asserting_ops
        .load(crate::sync::atomic::Ordering::Relaxed)
}

/// Outside tests no operator is wrapped.
#[cfg(not(test))]
fn asserting_ops(_: &Transaction) -> bool {
    false
}

/// The column of each slot of the rows of `plan`, and their number.
fn frame_of(plan: &crate::query::plan::Plan) -> (&[Slot], usize) {
    #[cfg(test)]
    if WHOLE_ROWS.with(std::cell::Cell::get) {
        return (&[], plan.names.len());
    }
    (&plan.columns, plan.width)
}

#[cfg(test)]
thread_local! {
    /// Whether the statements started on this thread keep a column per slot,
    /// which the tests compare with those that share them (rmp #673).
    pub(crate) static WHOLE_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The cursor of the prepared statement `p`, with the thread's statement
/// mark as its identifier, or a new one outside a statement.
fn start_prepared(
    p: Prepared,
    tx: &mut Transaction,
    session: &SessionCtx,
    profiling: bool,
) -> Result<Cursor, Error> {
    let mut graphs = Vec::new();
    let mut graph_types = Vec::new();
    for &g in &p.graph_ids {
        let (graph, graph_type) = match late_index(g) {
            None => (Some(tx.graph(g)?), graph_type_of(tx, g)?),
            Some(i) => open_late(tx, &p.plan.late[i])?,
        };
        graphs.push(graph);
        graph_types.push(graph_type);
    }
    let mut profiler = profiling.then(profile::Profiler::default);
    let asserting = asserting_ops(tx);
    let (slots, width) = frame_of(&p.plan);
    let root = Tree(ops::build(&p.plan.root, slots, &mut profiler, asserting));
    let subs = p
        .plan
        .subs
        .iter()
        .map(|s| Some(Tree(ops::build(s, slots, &mut profiler, asserting))))
        .collect();
    let cap = tx.engine().core().accountant.cap();
    let memory = tx.memory_limit.map_or(cap, |l| l.min(cap));
    let st = State {
        ledger: Ledger::sized(memory, p.plan.operators(), width),
        width,
        levels: p.plan.levels,
        params: p.params,
        graphs,
        graph_ids: p.graph_ids,
        late: p.plan.late.clone(),
        dropped: false,
        graph_types,
        args: Vec::new(),
        spare_args: Vec::new(),
        tables: Vec::new(),
        constants: Vec::new(),
        pins: crate::sync::Arc::default(),
        once: p.plan.once.clone(),
        sub_values: vec![None; p.plan.subs.len()],
        subs,
        now: crate::types::temporal::now(),
        session: session.clone(),
        check: None,
        iterations: 0,
        scan_rows: 0,
        type_checks: 0,
        counters: Counters::default(),
        external: BTreeMap::new(),
        warnings: Vec::new(),
        peak_memory: 0,
        profile: profiler,
        algo_phases: profile::AlgoPhases::default(),
        elements: (p.kind == StatementKind::Read && !p.catalog).then(Box::default),
        adjacency: adjacency::Adjacency::new(p.kind == StatementKind::Read && !p.catalog),
        label_sets: label_sets::LabelSets::default(),
    };
    let mut columns = p.columns;
    for (_, s) in &mut columns {
        *s = ops::column(slots, *s);
    }
    Ok(Cursor {
        root,
        st,
        plan: p.plan,
        columns,
        kind: p.kind,
        catalog: p.catalog,
        control: p.control,
        done: false,
        statement: counters::statement_or_new(),
        #[cfg(test)]
        recording: None,
    })
}

/// Parses, binds and plans `text` in `tx` for `session` with `params`, and
/// returns its cursor (the internal entry point of rmp #47). Any failure
/// aborts `tx`.
///
/// # Errors
///
/// The errors of the parser (42001), the binder, the planner and the
/// first operators.
pub(crate) fn run(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> Result<Cursor, Error> {
    entry(text, tx, session, params, false)
}

/// [`start`] for a statement of the application: any failure aborts `tx`.
/// In tests the statement is recorded (`test_support::record`).
fn entry(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
    profiling: bool,
) -> Result<Cursor, Error> {
    #[cfg(test)]
    let recording = crate::test_support::record::Recording::begin(text, tx, session, params);
    let r = start(text, tx, session, params, profiling).map_err(|e| fail(tx, e));
    #[cfg(test)]
    let r = match (r, recording) {
        (Ok(mut c), recording) => {
            c.recording = recording;
            Ok(c)
        }
        (Err(e), Some(recording)) => {
            recording.failed(&e);
            Err(e)
        }
        (Err(e), None) => Err(e),
    };
    r
}

/// [`run`] with every operator measured (PROFILE).
///
/// # Errors
///
/// As [`run`].
pub(crate) fn profile(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> Result<Cursor, Error> {
    entry(text, tx, session, params, true)
}

/// The error of an external object reference that no graph type is known for
/// (GH01). The URI is a value of the statement, so the message has not it.
pub(super) fn no_external() -> Error {
    Error::new(
        codes::C42002,
        "syntax error or access rule violation, invalid reference: an external object reference \
         that the application gives no graph type for",
    )
}

/// Asks every request of `p` ([`crate::auth::requests`]) through the host
/// of `session`; asks nothing without one.
///
/// # Errors
///
/// 42NFF for a refused request; storage errors of the catalog reads.
fn authorise(p: &Prepared, tx: &mut Transaction, session: &SessionCtx) -> Result<(), Error> {
    let Some(h) = &session.procs.host else {
        return Ok(());
    };
    let who = &session.principal;
    let reqs = crate::auth::requests(&p.plan, &p.graph_ids, &p.params, tx, who)?;
    h.authorise(who, &reqs, tx.engine().status())
}

/// Asks for the graphs that the prepared statement `p` gives to a routine
/// what each call asks when it runs ([`may_read`]). A graph that was dropped is
/// left out: the call fails with 22G11 for it.
///
/// # Errors
///
/// 42NFF for a refused request; storage errors of the catalog reads.
fn authorise_arguments(
    p: &Prepared,
    tx: &mut Transaction,
    session: &SessionCtx,
) -> Result<(), Error> {
    let Some(h) = &session.procs.host else {
        return Ok(());
    };
    let mut reqs = Vec::new();
    let (ids, late) = crate::auth::graph_arguments(&p.plan, &p.params);
    for path in late {
        let read = crate::auth::Action::Read;
        reqs.extend(crate::auth::on_late_graph(
            tx,
            read,
            &path,
            &session.principal,
        )?);
    }
    for id in ids {
        if tx.object(id)?.is_some_and(|o| o.kind == Kind::Graph) {
            reqs.push(crate::auth::on_graph(tx, crate::auth::Action::Read, id)?);
        }
    }
    h.authorise(&session.principal, &reqs, tx.engine().status())
}

/// Asks whether the statement's principal may read graph `id`, which the
/// statement gives to a routine (GP15).
///
/// # Errors
///
/// 42NFF if not; storage errors of the catalog reads.
pub(crate) fn may_read(cx: &mut Cx<'_>, id: u64) -> Result<(), Error> {
    let session = &cx.st.session;
    let Some(h) = &session.procs.host else {
        return Ok(());
    };
    let r = crate::auth::on_graph(cx.tx, crate::auth::Action::Read, id)?;
    h.authorise(&session.principal, &[r], cx.tx.engine().status())
}

/// Checks that graph `id`, the value of a graph expression, is in the catalog.
///
/// # Errors
///
/// 22G11 if it was dropped; storage errors of the read.
pub(crate) fn stored_graph(tx: &mut Transaction, id: u64) -> Result<(), Error> {
    match tx.object(id)? {
        Some(o) if o.kind == Kind::Graph => Ok(()),
        _ => Err(Error::new(
            codes::C22G11,
            "reference value, referent deleted: the graph was dropped",
        )),
    }
}

/// The plan of `text` with estimated rows, without executing it
/// (EXPLAIN, FR-OBS-005). It asks what running `text` asks (rmp #428): the
/// requests of the same plan, before any part of the plan, whose estimates
/// come from the graph's statistics, is returned. A failure aborts `tx`.
///
/// # Errors
///
/// As [`run`], without the operators'; 42NFF for a refused request.
pub(crate) fn explain(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
    params: &Params,
) -> Result<Description, Error> {
    let p = match check_params(params).and_then(|()| prepare(text, tx, session, params)) {
        Ok(p) => p,
        Err(e) => return Err(fail(tx, e)),
    };
    match authorise(&p, tx, session).and_then(|()| authorise_arguments(&p, tx, session)) {
        Ok(()) => Ok(p.plan.describe()),
        Err(e) => Err(fail(tx, e)),
    }
}

/// The levels a nested statement counts besides those of its plan, for the
/// stack its text, the routine that runs it and the expression that calls
/// the routine take: with them, a routine that calls itself through GQL is
/// refused at about 30 statements, as SQL Server refuses more than 32
/// ("Nested stored procedures", `@@NESTLEVEL`).
const NESTED_LEVELS: usize = 128;

/// Runs `text`, a statement of a procedure's context, in the transaction
/// `tx` of the calling statement whose state is `outer`, and returns its
/// rows (TS-24). With `read_only`, a statement that would modify data
/// fails with 42N02 before it runs. The statement is authorised as the
/// caller's statements are, through the session's host, and checks the
/// caller's status. `graph` is its current graph, or else the session's.
///
/// # Errors
///
/// 42001 when the plan, with those of the statements that called it, has
/// more than [`plan::MAX_PLAN_DEPTH`] levels; 42N02; 25G01 and 2D000 for a
/// transaction command, 42000 for a session command; the statement's
/// errors.
pub(crate) fn run_nested(
    text: &str,
    tx: &mut Transaction,
    outer: &mut State,
    params: &Params,
    graph: Option<u64>,
    read_only: bool,
) -> Result<Vec<Vec<Value>>, Error> {
    // The routine's own parameters only: one it forgets is missing, whatever
    // the caller's session has.
    let mut session = outer.session.clone();
    session.params = SessionParams::default();
    if let Some(id) = graph {
        session.current_graph = id;
    }
    let session = &session;
    check_params(params)?;
    let p = prepare(text, tx, session, params)?;
    let levels = outer.levels + NESTED_LEVELS + p.plan.levels;
    if levels > plan::MAX_PLAN_DEPTH {
        return Err(Error::new(
            codes::C42001,
            format!(
                "invalid syntax: statements that run inside each other are too complex (their \
                 plans have more than {} levels together): call fewer routines inside routines",
                plan::MAX_PLAN_DEPTH
            ),
        ));
    }
    if p.control.start.is_some() {
        return Err(Error::new(
            codes::C25G01,
            "invalid transaction state: active GQL-transaction",
        ));
    }
    if p.control.end.is_some() {
        return Err(Error::new(
            codes::C2D000,
            "invalid transaction termination: a procedure cannot end its caller's transaction",
        ));
    }
    if p.control.close || !p.control.session.is_empty() {
        return Err(Error::new(
            codes::C42000,
            "syntax error or access rule violation: a session command in a procedure",
        ));
    }
    if read_only && (p.catalog || p.kind != StatementKind::Read) {
        return Err(Error::new(
            codes::C42N02,
            "writing in read access mode: a read-only procedure ran a statement that modifies data",
        ));
    }
    authorise(&p, tx, session)?;
    let mut c = start_prepared(p, tx, session, false)?;
    c.resolve(tx)?;
    if let Some(ch) = &outer.check {
        c.set_check(ch.clone());
    }
    c.st.levels = levels;
    let mut out = Vec::new();
    let r = loop {
        match c.next_batch(tx) {
            Ok(Some(b)) => out.extend(b.rows().map(<[Value]>::to_vec)),
            Ok(None) => break Ok(out),
            Err(e) => break Err(e),
        }
    };
    // Its warnings are those of the calling statement, whose summary is the
    // only one there is (GA08).
    for w in c.warnings() {
        outer.warn(*w);
    }
    r
}

/// Every result row of a cursor (tests and the reference checks).
///
/// # Errors
///
/// As [`Cursor::next_batch`].
#[cfg(test)]
pub(crate) fn collect(c: &mut Cursor, tx: &mut Transaction) -> Result<Vec<Vec<Value>>, Error> {
    let mut out = Vec::new();
    while let Some(b) = c.next_batch(tx)? {
        out.extend(b.rows().map(<[Value]>::to_vec));
    }
    Ok(out)
}

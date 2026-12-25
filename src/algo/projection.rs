//! The projection of a run, on disk ([TS-25] Projection; rmp #63, #93).
//!
//! * **Snapshot.** A projection reads the caller's transaction: its node
//!   tree, then its adjacency tree, then (for edge properties) its edge
//!   tree, each in ordered chunks of [`SCAN_CHUNK`] entries through bulk
//!   cursors ([`crate::tx::Transaction::scan_chunk_in`], `ScanMode::Bulk`),
//!   so every interval it reads joins the read set like a query scan's
//!   (TS-15), the pages pass through the ring of bulk scans (rmp #84) and
//!   only one chunk is copied at a time.
//! * **Dense indexes.** Nodes that have one of `nodeLabels` (all with
//!   `"*"`) get indexes `0..n` in element-identifier order;
//!   [`DiskProjection`] is generic over the index type, `u32` below 2^32
//!   nodes and `usize` above ([`Any`]). A label or edge type that no
//!   element has selects nothing.
//! * **Arrays** (design Q5 §5.1). Each array is a [`BlockArray`] in the
//!   database's `tmp/` (`proj-<n>-<array>`, TS-05), removed when the
//!   projection is dropped: `ids`; a forward and a reverse compressed
//!   sparse row array in petgraph's `Csr` layout (`row` offsets, `col`
//!   targets, `u32` below 2^32 nodes; petgraph 0.8.3 `src/csr.rs`, below);
//!   `edge_ids` and `edge_types` by forward position; `rev_slot`, the
//!   forward position of each reverse entry; each edge property an
//!   entry's key names, an `f64` array in forward order and one in
//!   reverse order, as Kùzu keeps a relationship's properties per
//!   direction (R-KUZU @ `89f0263` `src/include/storage/table/rel_table.h:177-187`),
//!   so that incoming weighted edges are read in order; each node
//!   property an `f64` array; the label tokens and the vectors as row
//!   and value arrays. An absent or non-numeric property is NaN, as GDS
//!   projects it. Every edge is one entry, so parallel edges are kept, as
//!   GDS's default projection keeps them. Forward position `i` is the
//!   edge's index for petgraph's `EdgeIndexable`.
//! * **Build** (design Q5 §5.2), with no memory proportional to the
//!   graph: the node scan appends `ids`, the node
//!   properties, labels and vectors; the adjacency tree holds `(node, OUT,
//!   type, neighbour, edge)` and `(node, IN, …)` entries per edge
//!   (`src/storage/graph.rs` `adj_key`) in node order, so a merge with
//!   `ids` gives each entry's dense node; a sort by neighbour and a second
//!   merge with `ids` give the dense neighbour; a sort by direction and
//!   tree order (`seq`) writes the forward and reverse rows in the order
//!   the in-memory builder filled them; a sort by edge identifier, merged
//!   with the edge tree, pairs each edge's forward and reverse positions
//!   with its properties; a last sort by position writes `rev_slot` and
//!   the property arrays. Memory: the workspaces of at most two sorts
//!   (Q_op each, [`crate::query::exec::Workspace`]), one block buffer per
//!   array being written and one per `ids` reader. The in-memory builder
//!   of commit `57c9f23` is kept, under test only, as the oracle every
//!   disk array must equal ([`ram`]).
//! * **Label path** (rmp #228). When the projection names node labels
//!   whose nodes the statistics count at most 1/(3 × workers) of
//!   the graph's nodes (`LABEL_PATH_SHARE`, measured: the label path runs
//!   on one thread, the whole-tree scans on the workers) and the graph has an ONLINE node label lookup
//!   index (a new graph has one, TS-18), the node identifiers come from
//!   that index ([`crate::tx::Transaction::index_scan_chunk`], as the
//!   query's `NodeByLabelScan`), each node's record is read by key and
//!   filtered as the scan filters it, and the adjacency is read per kept
//!   node, by its key prefix or, with `relationshipTypes`, by one prefix
//!   per direction and type; with edge properties each projected edge's
//!   record is read by key. The ranges come in key order, so the build
//!   sees the entries of the whole-tree scans less those it would drop,
//!   in the same order, and the arrays are the same. The read set holds
//!   the index range and the keys and prefixes read instead of the whole
//!   trees, as a query's label scan and expansions record them. The
//!   choice by share follows PostgreSQL's planner, which takes an index
//!   scan over a sequential scan when few rows qualify, a random page
//!   costing 4 sequential ones by default (R-PG @ `e4c395d`
//!   `src/include/optimizer/cost.h:24-25`,
//!   `src/backend/optimizer/path/costsize.c:272, 547` `cost_seqscan`,
//!   `cost_index`). Neo4j GDS loads label-filtered graphs from its label
//!   index (orientation only, GPL).
//! * **Workers** (rmp #219, #241; FR-ALG-008). The build's workers are
//!   `readConcurrency`'s (`concurrency` bounds the computation only), at
//!   most the threads of the process-wide worker pool
//!   ([`crate::workers::cap`]), and every parallel part of the build runs
//!   as tasks of that pool, creating no thread. With more than one
//!   worker, the three tree
//!   scans run as parallel snapshot scans of that many tasks at once
//!   ([`par_scan`], [`crate::tx::parscan`]) when the transaction has not
//!   written to the tree: key ranges read at the transaction's snapshot,
//!   the node records decoded and filtered by the task that read them,
//!   the entries delivered to this thread in tree order, the read set the
//!   serial scan's. A transaction that wrote to a tree reads it through
//!   its cursor on this thread, which merges its own writes (`TxCursor`
//!   holds `&mut Transaction`); its node records are still decoded by
//!   the tasks ([`scan_map`], [`ordered`]). Each of the four
//!   sorts sorts its runs in parts, as many tasks
//!   ([`crate::storage::sort::Sorter::set_workers`]; every key ends with a
//!   unique sequence number, position or side), and each sorted stream is
//!   merged ahead of the step that reads it by a task, in two
//!   batches its sort's workspace grants ([`crate::storage::sort::Records`]),
//!   so the merge overlaps the step. Parts overlap in time (a scan's tasks
//!   read ahead while this thread sorts a full run in parts; a merge runs
//!   ahead of the step that reads it), but every spawn of the build takes
//!   a token of one budget of `cap(readConcurrency)` tasks
//!   ([`crate::workers::Tasks`]), so the build never runs more tasks at a
//!   time (FR-ALG-008); a spawn without a token runs on this thread. Where the memory refuses the buffers of that many
//!   workers, a scan halves its workers down to 2, then reads on this
//!   thread, and a merge ahead is read directly (FR-ALG-008); a sort's
//!   parts need no memory beyond its run. The arrays are written in the same
//!   order as with one thread, so the projection is the same. GAPBS builds
//!   its CSR with a parallel degree count, a parallel prefix sum and a
//!   parallel scatter by atomic fetch-and-add (R-GAPBS @ `941462c`
//!   `src/builder.h:80-126, 300-315`; BSD, studied): the scatter's order
//!   within a row depends on the schedule, which a projection whose
//!   positions are edge indexes cannot allow, so the sorts are parallel
//!   instead. Neo4j GDS loads with parallel scan tasks (orientation only,
//!   GPL).
//! * **In memory when it fits** (FR-ALG-004 as amended 2026-12-20; rmp
//!   #240 round 2). Every array is written through
//!   [`ArrayWriter::resident`]: its blocks are held in memory, each
//!   reserved before it is filled from the free part of the cap
//!   ([`super::mem::FreeShare`]: no eviction, a sixteenth of the cap and
//!   [`STATE_PER_NODE`] bytes per node left free, within the transaction's
//!   memory limit less its headroom); an array whose next block is
//!   refused goes to its file and the build goes on on disk, so the arrays
//!   are the same either way and the accessors below are one
//!   implementation. The sorts take memory past Q_op from the same share,
//!   so a sort whose input fits spills nothing. A run that took such
//!   memory and then fails for want of memory is built and computed again
//!   with the share off ([`super::invoke`]).
//! * **Reading** (design Q5 §5.3). Positioned reads of whole blocks, each
//!   checked against its CRC-32C. Every array keeps the blocks its readers
//!   verified in a direct-mapped table of one slot per block, the arrays of
//!   a projection together within a sixteenth of the cap (rmp #218;
//!   [`BlockArray::cache`]), and past it within the free part of the cap
//!   (rmp #240 round 2), so a block is read and checked once while it
//!   stays in its slot; workers share the slots, each under its own
//!   lock. An array of at most 16 384 blocks reads its cached blocks
//!   without a lock, and blocks past the budget go through 16 overflow
//!   slots of the array ([`BlockArray::cache`]). A derived graph's arrays do the same within
//!   a budget of their own, a sixteenth of the cap, the share of the
//!   operator workspace their sort released ([`RunCsr::finish`], rmp
//!   #240).
//!   An adjacency iterator ([`Adj`], [`Edges`]) holds an inline buffer of
//!   [`BUF`] entries, refilled from the `col`, `rev_slot` and weight
//!   arrays, and allocates nothing.
//! * **Sticky error.** A read or CRC failure inside an accessor or an
//!   iterator, which cannot return it (petgraph's traits are
//!   infallible), stores the first error in the projection
//!   ([`DiskProjection::check`]) and ends the iterator. The scheduler's
//!   status check of every block fails with it, and [`super::invoke`]
//!   checks it after the entry returns, before any row is returned or
//!   written: the shape of `core::io::Write::write_fmt`'s adapter, which
//!   keeps the I/O error behind an infallible `fmt::Write` and returns it
//!   at the end (Rust `library/core/src/io/write.rs`, pattern only).
//! * **Orientation** (TS-25): `NATURAL` reads the forward array as the
//!   outgoing edges, `REVERSE` the reverse array, `UNDIRECTED` both, so
//!   each edge is seen from both ends and a self-loop twice.
//! * **Undirected edges** (rmp #580). In `NATURAL` and `REVERSE` an
//!   undirected edge can be followed from either end, as in a mixed graph:
//!   each of its adjacency entries is a forward and a reverse entry, so the
//!   arrays are those of two opposite directed edges with one identifier
//!   (of one directed edge for a self-loop), and the edge counts twice in
//!   [`DiskProjection`]'s number of edges. An algorithm for directed graphs
//!   therefore sees a cycle of two nodes in it: it is no edge of an acyclic
//!   graph, and its ends are strongly connected. In `UNDIRECTED` it has one
//!   entry in each array, as a directed edge from its lower end has.
//! * **petgraph.** `&DiskProjection` implements petgraph's visit traits,
//!   `IntoNeighborsDirected` and `IntoEdgesDirected` included, so its
//!   functions run on it unchanged; edge weights are the first edge
//!   property, or 1.0 without one.
//!
//! **Origin.** The `row`/`column` layout and the shape of the visit-trait
//! implementations follow petgraph 0.8.3 (crates.io; repository commit
//! `162903562ce5`), `src/csr.rs` (`Csr`, `Neighbors`, `EdgeReference`,
//! the `IntoNeighbors`, `IntoEdges`, `NodeIndexable`, `Visitable`
//! impls), modified: two arrays, parallel edges, orientation, the
//! directed traits, no weights per node, arrays on disk. petgraph's
//! licence (`LICENSE-MIT`; petgraph is MIT OR Apache-2.0, used here under
//! MIT):
//!
//! > Copyright (c) 2015
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining
//! > a copy of this software and associated documentation files (the
//! > "Software"), to deal in the Software without restriction, including
//! > without limitation the rights to use, copy, modify, merge, publish,
//! > distribute, sublicense, and/or sell copies of the Software, and to
//! > permit persons to whom the Software is furnished to do so, subject to
//! > the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be
//! > included in all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! > NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS
//! > BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN
//! > ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
//! > CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! > SOFTWARE.
//!
//! [TS-25]: ../../docs/technical-spec/algorithms.md

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

use petgraph::Direction;
use petgraph::graph::IndexType;
use petgraph::visit::{
    Data, EdgeCount, EdgeIndexable, EdgeRef, GraphBase, GraphProp, IntoEdgeReferences, IntoEdges,
    IntoEdgesDirected, IntoNeighbors, IntoNeighborsDirected, IntoNodeIdentifiers,
    NodeCompactIndexable, NodeCount, NodeIndexable, VisitMap, Visitable,
};

use super::mem::Mem;
use crate::catalog::TokenKind;
use crate::catalog::stats::StatKey;
use crate::error::Error;
use crate::index::{Entity, SchemaKind};
use crate::query::exec::Workspace;
use crate::storage::engine::Core;
use crate::storage::graph::{
    Graph, IN, OUT, UND, decode_adj, decode_edge, element_key, element_of,
};
use crate::storage::sort::{Records, Sorted};
#[cfg(test)]
use crate::storage::spill::SpillDir;
#[cfg(test)]
use crate::storage::spill::array::Elem;
use crate::storage::spill::array::{
    ARRAY_WRITER_MEMORY, ArrayWriter, BlockArray, CacheBudget, CsrBuilder, Cursor, DiskCsr, Equal,
    FreeMem, Taken,
};
use crate::storage::spill::{BLOCK, Budget};
use crate::types::Value;
use crate::types::record;
// A scan chunk: one buffer per chunk, not two allocations per entry (rmp
// #219 profile: the copies were 12 % of the statement's thread on Portal
// co-award).
use crate::tx::cursor::ScanMode;
use crate::tx::parscan::{Chunk, ScanFail};

#[cfg(test)]
pub(crate) mod ram;

/// The index type of a projection: `u32` or `usize`.
pub(crate) trait Ix: IndexType + Send + Sync {}

impl<T: IndexType + Send + Sync> Ix for T {}

/// Entries copied per scan call.
pub(crate) const SCAN_CHUNK: usize = 4096;

/// Entries an adjacency iterator buffers (module documentation). The
/// design's 512 (Q5 §5.3) is lowered: petgraph's `tarjan_scc` recurses
/// once per node of a depth-first path with one neighbours iterator per
/// level on the thread's stack (petgraph 0.8.3
/// `src/algo/scc/tarjan_scc.rs:94`), and 512 entries of three words
/// would take 12 KiB per level; 32 take under 1 KiB, near the in-memory
/// iterator's footprint.
pub(crate) const BUF: usize = 32;

/// Bytes per node a build leaves free for the computation after it, when
/// it holds its arrays in memory (FR-ALG-004, rmp #240 round 2 A8): four
/// 8-byte values per node, the state of an iterative entry (PageRank's
/// two score arrays and degrees, WCC's labels) that reserves its state
/// once the projection is built. An estimate, not a bound: an entry that
/// needs more reserves it from the cap, the pool evicting first, as it
/// did before.
const STATE_PER_NODE: u64 = 32;

/// The spill-file kind of projection arrays and derived graphs (TS-05).
pub(crate) const PROJ_KIND: &str = "proj";

/// Which arrays a run reads as outgoing and incoming edges (module
/// documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Orientation {
    Natural,
    Reverse,
    Undirected,
}

impl Orientation {
    /// The orientation a parameter record names.
    pub(crate) fn of(name: Option<&str>) -> Orientation {
        match name {
            Some("REVERSE") => Orientation::Reverse,
            Some("UNDIRECTED") => Orientation::Undirected,
            _ => Orientation::Natural,
        }
    }
}

/// What a run projects.
#[derive(Debug, Clone, Default)]
pub(crate) struct Spec {
    /// Labels a node needs one of; `None` for every node.
    pub(crate) labels: Option<Vec<String>>,
    /// Edge types; `None` for every type.
    pub(crate) types: Option<Vec<String>>,
    /// Edge properties loaded as arrays, in this order.
    pub(crate) edge_props: Vec<String>,
    /// Node properties loaded as arrays, in this order.
    pub(crate) node_props: Vec<String>,
    /// Keep each edge's type token ([`DiskProjection::edge_type`]).
    pub(crate) edge_types: bool,
    /// Keep each node's label tokens ([`DiskProjection::labels_of`]).
    pub(crate) node_labels: bool,
    /// Node properties loaded as vectors ([`DiskProjection::vectors`]),
    /// in this order.
    pub(crate) vector_props: Vec<String>,
}

/// One node property loaded as a vector per node (k-means, HDBSCAN, KNN;
/// rmp #65, #66), in memory: the values of node `v` are
/// `val[row[v]..row[v + 1]]`. A number is a vector of one value, a list
/// of numbers its values (a non-numeric element is NaN); any other value,
/// or none, an empty vector.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Vectors {
    pub(crate) row: Vec<usize>,
    pub(crate) val: Vec<f64>,
    /// Every value present was a number, not a list (GDS compares scalar
    /// properties with another metric than arrays).
    pub(crate) scalar: bool,
}

impl Vectors {
    /// The vector of node `v`.
    pub(crate) fn of(&self, v: usize) -> &[f64] {
        &self.val[self.row[v]..self.row[v + 1]]
    }
}

/// Elements the oracle's fingerprint reads at a time
/// ([`DiskProjection::fingerprint`]).
#[cfg(test)]
const FINGERPRINT_CHUNK: usize = 4096;

/// The targets of a compressed sparse row array: `u32` below 2^32 nodes.
#[derive(Debug)]
pub(crate) enum Cols {
    Small(BlockArray<u32>),
    Large(BlockArray<u64>),
}

impl Cols {
    #[cfg(test)]
    fn len(&self) -> u64 {
        match self {
            Cols::Small(a) => a.len(),
            Cols::Large(a) => a.len(),
        }
    }

    #[cfg(test)]
    fn reads(&self) -> u64 {
        match self {
            Cols::Small(a) => a.reads(),
            Cols::Large(a) => a.reads(),
        }
    }

    /// Targets `start .. start + out.len()`.
    fn read(&self, start: u64, out: &mut [u64]) -> Result<(), Error> {
        match self {
            Cols::Large(a) => Ok(a.read(start, out)?),
            Cols::Small(a) => {
                let mut tmp = [0u32; BUF];
                for (i, chunk) in out.chunks_mut(BUF).enumerate() {
                    let t = &mut tmp[..chunk.len()];
                    a.read(start + (i * BUF) as u64, t)?;
                    for (o, x) in chunk.iter_mut().zip(t.iter()) {
                        *o = u64::from(*x);
                    }
                }
                Ok(())
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn all(&self) -> Vec<u64> {
        let mut out = vec![0u64; self.len() as usize];
        self.read(0, &mut out).expect("a readable array");
        out
    }
}

/// The vectors of one property on disk ([`Vectors`]).
#[derive(Debug)]
pub(crate) struct DiskVectors {
    row: BlockArray<u64>,
    val: BlockArray<f64>,
    scalar: bool,
}

/// The first error of a projection's reads (module documentation).
#[derive(Debug, Default)]
pub(crate) struct Sticky(OnceLock<Error>);

impl Sticky {
    /// Keeps `e` if no error was kept before.
    pub(crate) fn fail(&self, e: Error) {
        let _ = self.0.set(e);
    }

    /// The kept error, if any.
    ///
    /// # Errors
    ///
    /// The kept error.
    pub(crate) fn check(&self) -> Result<(), Error> {
        match self.0.get() {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

/// A projection on disk (module documentation).
#[derive(Debug)]
pub(crate) struct DiskProjection<I> {
    n: usize,
    m: usize,
    /// The element identifier of each dense index, ascending.
    ids: BlockArray<u64>,
    fwd_row: BlockArray<u64>,
    fwd_col: Cols,
    rev_row: BlockArray<u64>,
    rev_col: Cols,
    /// The element identifier of the edge at each forward position.
    edge_ids: BlockArray<u64>,
    /// The forward position of the edge at each reverse position.
    rev_slot: BlockArray<u64>,
    /// Edge property arrays by forward position ([`Spec::edge_props`]).
    edge_props: Vec<BlockArray<f64>>,
    /// The same, by reverse position.
    rev_props: Vec<BlockArray<f64>>,
    /// Node property arrays by dense index ([`Spec::node_props`]).
    node_props: Vec<BlockArray<f64>>,
    /// The type token of the edge at each forward position, if
    /// [`Spec::edge_types`]; empty otherwise.
    edge_types: BlockArray<u64>,
    /// The label tokens of node `v`: `label_col[label_row[v] ..
    /// label_row[v + 1]]`, if [`Spec::node_labels`]; empty otherwise.
    label_row: BlockArray<u64>,
    label_col: BlockArray<u64>,
    vectors: Vec<DiskVectors>,
    pub(crate) orientation: Orientation,
    sticky: Arc<Sticky>,
    _i: PhantomData<I>,
}

/// A projection of either index type (module documentation).
#[derive(Debug)]
pub(crate) enum Any {
    Small(DiskProjection<u32>),
    Large(DiskProjection<usize>),
}

impl Any {
    /// The first error of the projection's reads ([`Sticky`]).
    pub(crate) fn sticky(&self) -> Arc<Sticky> {
        match self {
            Any::Small(p) => p.sticky.clone(),
            Any::Large(p) => p.sticky.clone(),
        }
    }
}

/// Runs `$body` with `$p` bound to the projection of either index type.
macro_rules! with_projection {
    ($any:expr, $p:ident => $body:expr) => {
        match $any {
            $crate::algo::projection::Any::Small($p) => $body,
            $crate::algo::projection::Any::Large($p) => $body,
        }
    };
}
pub(crate) use with_projection;

/// A property value as a projection holds it: NaN when absent or not a
/// number.
fn number(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Int(i)) => *i as f64,
        Some(Value::Float(f)) => *f,
        _ => f64::NAN,
    }
}

fn corrupt(what: &str) -> Error {
    crate::query::expr::internal(what)
}

/// Bytes of a scan chunk past which it ends, beside [`SCAN_CHUNK`]
/// entries: a chunk's buffer is allocated at this size once, and grows
/// only for an entry that does not fit, by that entry; a chunk handed to
/// a worker is charged this much ([`scan_map`]).
const SCAN_BYTES: usize = 128 << 10;

/// Reads the chunk of `tree` from `lo` into `chunk`: at most
/// [`SCAN_CHUNK`] entries, ending after the entry that reaches
/// [`SCAN_BYTES`] bytes. Returns the key to resume from, `None` at the end of the tree:
/// the read of the entries is the one of [`Transaction::scan_chunk_in`]
/// with the same last entry, whose resume key is the last key followed by
/// a zero byte.
///
/// [`Transaction::scan_chunk_in`]: crate::tx::Transaction::scan_chunk_in
fn read_chunk(
    mem: &mut Mem<'_>,
    tree: crate::storage::btree::Tree,
    lo: &[u8],
    chunk: &mut Chunk,
) -> Result<Option<Vec<u8>>, Error> {
    read_range(mem, ScanMode::Bulk, tree, lo, None, chunk)
}

/// [`read_chunk`] of the keys from `lo` below `hi`, through a cursor of
/// `mode`.
fn read_range(
    mem: &mut Mem<'_>,
    mode: ScanMode,
    tree: crate::storage::btree::Tree,
    lo: &[u8],
    hi: Option<&[u8]>,
    chunk: &mut Chunk,
) -> Result<Option<Vec<u8>>, Error> {
    mem.check_now()?;
    chunk.buf.clear();
    chunk.ends.clear();
    if chunk.buf.capacity() < SCAN_BYTES {
        chunk.buf.reserve_exact(SCAN_BYTES);
        chunk.ends.reserve_exact(SCAN_CHUNK);
    }
    let mut full = false;
    let next = mem
        .tx
        .scan_chunk_in(mode, tree, lo, hi, SCAN_CHUNK, |k, v| {
            let need = k.len() + v.len();
            if chunk.buf.capacity() - chunk.buf.len() < need {
                chunk.buf.reserve_exact(need);
            }
            chunk.buf.extend_from_slice(k);
            let kend = chunk.buf.len();
            chunk.buf.extend_from_slice(v);
            chunk.ends.push((kend, chunk.buf.len()));
            full = chunk.buf.len() >= SCAN_BYTES;
            !full
        })?;
    if full {
        let (&(kend, _), at) = (chunk.ends.last().expect("an entry"), chunk.ends.len());
        let start = if at > 1 { chunk.ends[at - 2].1 } else { 0 };
        let mut r = Vec::with_capacity(kend - start + 1);
        r.extend_from_slice(&chunk.buf[start..kend]);
        r.push(0);
        return Ok(Some(r));
    }
    Ok(next)
}

/// Every entry of `tree` (`g`'s node, edge or adjacency tree), one chunk
/// at a time, through `f`; the statement's status is checked per chunk.
fn scan(
    mem: &mut Mem<'_>,
    tree: crate::storage::btree::Tree,
    mut f: impl FnMut(&mut Mem<'_>, &[u8], &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut lo: Vec<u8> = Vec::new();
    let mut chunk = Chunk::default();
    loop {
        let next = read_chunk(mem, tree, &lo, &mut chunk)?;
        for (k, v) in chunk.entries() {
            f(mem, k, v)?;
        }
        match next {
            Some(k) => lo = k,
            None => return Ok(()),
        }
    }
}

/// Every entry of `tree`, in tree order, read on `workers` threads by a
/// parallel snapshot scan (rmp #219, [`crate::tx::parscan`]): `work` runs
/// on the worker that read each chunk, and `deliver` gets each chunk and
/// its `work` result on this thread, the statement's status checked per
/// chunk. The scan runs on the most workers, from `workers` halving down
/// to 2, for which an operator workspace grants the chunks in flight
/// (`2 × workers + 1`, and a leaf scan per worker, [`SCAN_BYTES`] each,
/// released when the scan ends). Returns `false`, having read nothing,
/// when `workers` is 1, when the workspace grants 2 workers none, or when the transaction must read the tree through a cursor (it
/// wrote to it: [`crate::tx::Transaction::par_scan`]).
///
/// # Errors
///
/// The first error of the scan or of `deliver`, in tree order; a read
/// error aborts the transaction, as a cursor's does.
fn par_scan<O: Send>(
    mem: &mut Mem<'_>,
    tree: crate::storage::btree::Tree,
    workers: usize,
    tasks: &crate::workers::Tasks,
    work: impl Fn(&Chunk) -> O + Sync,
    mut deliver: impl FnMut(&mut Mem<'_>, &Chunk, O) -> Result<(), Error>,
) -> Result<bool, Error> {
    if workers <= 1 {
        return Ok(false);
    }
    let mut ws = Workspace::default();
    // The most workers, halving down to 2, whose chunks the workspace
    // grants.
    let mut granted = 0;
    let mut w = workers;
    while w >= 2 {
        if mem
            .budget(&mut ws)
            .try_grow(((3 * w + 1) * SCAN_BYTES) as u64)?
        {
            granted = w;
            break;
        }
        w /= 2;
    }
    if granted == 0 {
        return Ok(false);
    }
    let workers = granted;
    let Some(pool) = crate::workers::pool() else {
        return Ok(false);
    };
    let Some(ps) = mem.tx.par_scan(tree, true)? else {
        return Ok(false);
    };
    #[cfg(test)]
    let before = crate::tx::parscan::runs();
    let (status, iterations) = (mem.check(), mem.st.iterations);
    let r = ps.run(
        pool,
        tasks,
        workers,
        SCAN_CHUNK,
        SCAN_BYTES,
        || status.as_ref().map_or(Ok(()), |c| c(iterations)),
        work,
        |c, o| {
            mem.check_now()?;
            deliver(mem, c, o)
        },
    );
    #[cfg(test)]
    {
        let ranges = crate::tx::parscan::runs().1 - before.1;
        probe::used_scan(workers.min(usize::try_from(ranges).unwrap_or(usize::MAX)));
    }
    drop(ws);
    match r {
        Ok(passed) => {
            mem.tx.entries_read += passed;
            Ok(true)
        }
        Err(ScanFail::Storage(e)) => Err(mem.tx.abort_with(e).into()),
        Err(ScanFail::Deliver(e)) => Err(e),
    }
}

/// [`scan`] on `workers` threads ([`par_scan`]), `f` called on this
/// thread in tree order; serially when the parallel scan is not allowed.
fn scan_on(
    mem: &mut Mem<'_>,
    tree: crate::storage::btree::Tree,
    workers: usize,
    tasks: &crate::workers::Tasks,
    mut f: impl FnMut(&mut Mem<'_>, &[u8], &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let done = par_scan(
        mem,
        tree,
        workers,
        tasks,
        |_| (),
        |mem, c, ()| {
            for (k, v) in c.entries() {
                f(mem, k, v)?;
            }
            Ok(())
        },
    )?;
    if done {
        return Ok(());
    }
    scan(mem, tree, f)
}

/// [`scan`] with `map` run on `workers` threads and its results handed
/// to `f` in tree order (rmp #219), when `workers` is above 1 and an
/// operator workspace grants the chunks in flight (2 per worker, else 2,
/// [`SCAN_BYTES`] each, released when the scan ends); else on this thread. The scan itself
/// reads the caller's transaction on this thread: a transaction is used by
/// one thread (`&mut Transaction`, `src/tx/cursor.rs` `TxCursor`).
///
/// # Errors
///
/// The first error of the scan, of `map` or of `f`, in tree order.
fn scan_map<T: Send>(
    mem: &mut Mem<'_>,
    tree: crate::storage::btree::Tree,
    workers: usize,
    tasks: &crate::workers::Tasks,
    map: impl Fn(&[u8], &[u8]) -> Result<T, Error> + Sync,
    mut f: impl FnMut(T) -> Result<(), Error>,
) -> Result<(), Error> {
    let map = &map;
    let done = par_scan(
        mem,
        tree,
        workers,
        tasks,
        |c| -> Vec<Result<T, Error>> { c.entries().map(|(k, v)| map(k, v)).collect() },
        |_, _, out| {
            for r in out {
                f(r?)?;
            }
            Ok(())
        },
    )?;
    if done {
        return Ok(());
    }
    let mut ws = Workspace::default();
    let mut window = 0;
    if workers > 1 {
        for w in [2 * workers, 2] {
            if mem.budget(&mut ws).try_grow((w * SCAN_BYTES) as u64)? {
                window = w;
                break;
            }
        }
    }
    let pool = crate::workers::pool();
    let (true, Some(pool)) = (window > 0, pool) else {
        return scan(mem, tree, |_, k, v| f(map(k, v)?));
    };
    #[cfg(test)]
    probe::used_scan(workers);
    let mut lo: Option<Vec<u8>> = Some(Vec::new());
    let (status, iterations) = (mem.check(), mem.st.iterations);
    ordered(
        pool,
        tasks,
        workers,
        window,
        || -> Result<Option<Chunk>, Error> {
            let Some(from) = lo.take() else {
                return Ok(None);
            };
            let mut chunk = Chunk::default();
            lo = read_chunk(mem, tree, &from, &mut chunk)?;
            Ok(Some(chunk))
        },
        |c: Chunk| {
            let out: Vec<Result<T, Error>> = c.entries().map(|(k, v)| map(k, v)).collect();
            (out, c)
        },
        |(out, _)| {
            for r in out.drain(..) {
                f(r?)?;
            }
            Ok(())
        },
        || status.as_ref().map_or(Ok(()), |c| c(iterations)),
    )?;
    drop(ws);
    Ok(())
}

/// What a task of [`ordered`] reports.
enum Done<O> {
    Ran(u64, std::thread::Result<O>),
    /// A task dropped this many results.
    Dropped(u64),
}

/// Calls `deliver` with `work(batch)` for every batch `next` returns, in
/// the order `next` returns them, `work` running as tasks of `pool`, at
/// most `workers` of them at once, each spawned with a token of `tasks`
/// (rmp #241 DECISION 2231), and at most `window` batches read and not
/// yet dropped; each result a task computed is dropped by a task after
/// `deliver` returns, so it is freed on a pool thread, where it was
/// allocated (the contract of [`crate::ops::bulk::par::ordered`], rmp
/// #216, on the worker pool instead of threads of its own; rmp #241).
/// When no token is free and no task is in flight, this thread runs
/// `work` itself and drops that result itself. No task waits for this
/// thread ([`crate::workers`]): a task runs one batch and ends. While it
/// waits for a task, this thread runs `check` every [`POLL`]. An error of
/// `next` is returned after the batches read before it are delivered; at
/// the first error of `deliver` or `check` the batches in flight are
/// dropped. A panic of `work` is resumed on this thread.
///
/// # Errors
///
/// The first error of `next`, `deliver` or `check`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn ordered<I, O, E>(
    pool: &rayon_core::ThreadPool,
    tasks: &crate::workers::Tasks,
    workers: usize,
    window: usize,
    mut next: impl FnMut() -> Result<Option<I>, E>,
    work: impl Fn(I) -> O + Sync,
    mut deliver: impl FnMut(&mut O) -> Result<(), E>,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<(), E>
where
    I: Send,
    O: Send,
{
    crate::workers::debug_assert_outside_pool();
    let workers = workers.max(1) as u64;
    let window = (window.max(1) as u64).max(workers);
    let (out_tx, results) = std::sync::mpsc::channel::<Done<O>>();
    let work = &work;
    let (r, panicked) = pool.in_place_scope(|s| {
        let (mut sent, mut ran, mut delivered, mut dropped) = (0u64, 0u64, 0u64, 0u64);
        // Drop tasks spawned and not yet reported.
        let mut dropping = 0u64;
        let mut done = false;
        let mut failed: Option<E> = None;
        // Results by sequence number, and whether a task computed them.
        let mut early: BTreeMap<u64, (O, bool)> = BTreeMap::new();
        // Delivered results of tasks waiting for a token to be dropped.
        let mut pending: Vec<O> = Vec::new();
        let spawn_drop = |pending: &mut Vec<O>, token: crate::workers::Token| {
            let batch = std::mem::take(pending);
            let n = batch.len() as u64;
            let tx = out_tx.clone();
            s.spawn(move |_| {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(batch)));
                drop(token);
                let _ = tx.send(Done::Dropped(n));
            });
        };
        loop {
            if !pending.is_empty() {
                // With nothing of this call in flight, only the build's
                // other stages hold the tokens, and their tasks end
                // without this thread: waiting for one is safe.
                let token = if sent == ran && dropping == 0 {
                    Some(tasks.take())
                } else {
                    tasks.try_take()
                };
                if let Some(t) = token {
                    spawn_drop(&mut pending, t);
                    dropping += 1;
                }
            }
            // Tasks in flight: sent and not ran; batches held: sent and
            // not dropped.
            let mut progressed = false;
            while !done && sent - ran < workers && sent - dropped < window {
                let token = tasks.try_take();
                if token.is_none() && sent > ran {
                    break;
                }
                match next() {
                    Ok(Some(batch)) => {
                        let seq = sent;
                        sent += 1;
                        if let Some(token) = token {
                            let tx = out_tx.clone();
                            s.spawn(move |_| {
                                let o =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        work(batch)
                                    }));
                                drop(token);
                                let _ = tx.send(Done::Ran(seq, o));
                            });
                        } else {
                            // PERF: no token is free: this thread works
                            // (rmp #241 DECISION 2231).
                            ran += 1;
                            early.insert(seq, (work(batch), false));
                            progressed = true;
                        }
                    }
                    Ok(None) => done = true,
                    Err(e) => {
                        done = true;
                        failed = Some(e);
                    }
                }
            }
            while let Some((mut o, by_task)) = early.remove(&delivered) {
                let r = deliver(&mut o);
                delivered += 1;
                progressed = true;
                if by_task {
                    pending.push(o);
                } else {
                    drop(o);
                    dropped += 1;
                }
                if let Err(e) = r {
                    if !pending.is_empty() {
                        let t = tasks.take();
                        spawn_drop(&mut pending, t);
                    }
                    return (Err(e), None);
                }
            }
            if done && delivered == sent {
                if !pending.is_empty() {
                    let t = tasks.take();
                    spawn_drop(&mut pending, t);
                }
                return (failed.map_or(Ok(()), Err), None);
            }
            if progressed {
                continue;
            }
            // A task always reports: a batch in flight or a drop task (a
            // result held and not dropped is in flight, pending with a
            // drop task spawned, or delivered by this thread).
            let msg = loop {
                match results.recv_timeout(POLL) {
                    Ok(m) => break m,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if let Err(e) = check() {
                            if !pending.is_empty() {
                                let t = tasks.take();
                                spawn_drop(&mut pending, t);
                            }
                            return (Err(e), None);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        unreachable!("this thread holds a sender")
                    }
                }
            };
            match msg {
                Done::Dropped(n) => {
                    dropped += n;
                    dropping -= 1;
                }
                Done::Ran(_, Err(p)) => return (Ok(()), Some(p)),
                Done::Ran(seq, Ok(o)) => {
                    ran += 1;
                    early.insert(seq, (o, true));
                }
            }
        }
    });
    if let Some(p) = panicked {
        std::panic::resume_unwind(p);
    }
    r
}

/// How long a build's thread waits for a task before it runs the
/// statement's status check again ([`crate::tx::parscan`]'s period).
const POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// What the node scan keeps of a node: its identifier, then, when the
/// projection decodes nodes, its numeric properties, its vectors and its
/// labels.
struct NodeRow {
    id: u64,
    props: Vec<f64>,
    vectors: Vec<VectorValue>,
    labels: Vec<u64>,
}

/// A node's value of a vector property.
enum VectorValue {
    None,
    Scalar(f64),
    List(Vec<f64>),
}

/// The tokens of `names` of `kind`; `None` for `None`. Names no element
/// has are left out (module documentation).
fn tokens(mem: &Mem<'_>, kind: TokenKind, names: Option<&Vec<String>>) -> Option<BTreeSet<u64>> {
    names.map(|ns| {
        ns.iter()
            .filter_map(|n| mem.tx.engine().token_id(kind, n))
            .collect()
    })
}

/// A sort of a run's projection or derived graph with its own operator
/// workspace (design Q1 of M-S8Q): its runs are `op-<n>` files in
/// `tmp/`, its memory Q_op, and past Q_op memory taken from the free part
/// of the cap when the run gives one (rmp #240 round 2,
/// [`Mem::budget_free`]).
pub(crate) struct RunSort {
    sorter: crate::storage::sort::Sorter,
    hold: Hold,
    free: Option<Arc<dyn FreeMem>>,
}

/// The memory of a finished [`RunSort`]'s buffers: its workspace and what
/// it took from the free part of the cap.
#[derive(Default)]
pub(crate) struct Hold {
    ws: Workspace,
    extra: Option<Taken>,
}

impl Hold {
    /// The budget of this memory ([`Mem::budget_free`] with `free`).
    fn budget<'a, 'r>(
        &'a mut self,
        mem: &'a mut Mem<'r>,
        free: Option<&'a Arc<dyn FreeMem>>,
    ) -> super::mem::RunBudget<'a, 'r> {
        match free {
            Some(f) => mem.budget_free(&mut self.ws, f, &mut self.extra),
            None => mem.budget(&mut self.ws),
        }
    }
}

impl RunSort {
    pub(crate) fn new(mem: &Mem<'_>) -> RunSort {
        RunSort {
            sorter: mem.tx.engine().op_sorter(),
            hold: Hold::default(),
            free: None,
        }
    }

    /// A sort whose runs are sorted in parts with tasks of `tasks`, a
    /// budget the build's stages share (rmp #241 DECISION 2231), its keys
    /// unique ([`crate::storage::sort::Sorter::set_tasks`]), and that
    /// takes memory past Q_op from `free`.
    pub(crate) fn with_tasks(
        mem: &Mem<'_>,
        tasks: &crate::workers::Tasks,
        free: &Arc<dyn FreeMem>,
    ) -> RunSort {
        let mut r = RunSort::new(mem);
        if tasks.limit() > 1 {
            r.sorter.set_tasks(tasks.clone());
        }
        r.free = Some(free.clone());
        r
    }

    /// Declares the input ([`crate::storage::sort::Sorter::expect`]).
    pub(crate) fn expect(&mut self, records: u64, bytes: u64) {
        self.sorter.expect(records, bytes);
    }

    pub(crate) fn push(
        &mut self,
        mem: &mut Mem<'_>,
        key: &[u8],
        value: &[u8],
    ) -> Result<(), Error> {
        let mut b = self.hold.budget(mem, self.free.as_ref());
        self.sorter.push_in(key, value, &mut b)
    }

    /// The records in key order, with the memory that holds their
    /// buffers.
    pub(crate) fn finish(self, mem: &mut Mem<'_>) -> Result<(Sorted, Hold), Error> {
        let mut hold = self.hold;
        let sorted = {
            let mut b = hold.budget(mem, self.free.as_ref());
            self.sorter.finish_in(&mut b)?
        };
        Ok((sorted, hold))
    }
}

/// A [`CsrBuilder`] with its own operator workspace ([`RunSort`]), memory
/// past Q_op and cached blocks past its budget taken from the free part
/// of the cap (rmp #240 round 2).
pub(crate) struct RunCsr {
    csr: CsrBuilder,
    hold: Hold,
    free: Arc<dyn FreeMem>,
}

impl RunCsr {
    /// A builder of a derived graph over `n` nodes (design Q5 §5.4).
    pub(crate) fn new(mem: &Mem<'_>, n: usize, payload: bool, equal: Equal) -> RunCsr {
        RunCsr {
            csr: CsrBuilder::new(mem.tx.engine().op_sorter(), n as u64, payload, equal),
            hold: Hold::default(),
            free: mem.free_share(),
        }
    }

    pub(crate) fn push(
        &mut self,
        mem: &mut Mem<'_>,
        u: usize,
        v: usize,
        tie: u64,
        w: u64,
    ) -> Result<(), Error> {
        let mut b = self.hold.budget(mem, Some(&self.free));
        self.csr.push(u as u64, v as u64, tie, w, &mut b)
    }

    pub(crate) fn finish(self, mem: &mut Mem<'_>) -> Result<DiskCsr, Error> {
        let mut hold = self.hold;
        mem.grow(3 * ARRAY_WRITER_MEMORY)?;
        let mut dir = mem.tx.engine().spill_dir(PROJ_KIND);
        let mut csr = {
            let mut b = hold.budget(mem, Some(&self.free));
            self.csr.finish(&mut dir, &mut b)?
        };
        // The sort's memory is released before the cache takes any.
        drop(hold);
        // PERF: a derived graph keeps the blocks its readers verify, within
        // a budget of its own of a sixteenth of the cap, the share of the
        // operator workspace its sort held and has released (rmp #240:
        // uncached, 169 read its 1.89 MB derived graph 36 745 times over),
        // and past it in memory the cap has free (rmp #240 round 2).
        let core = mem.tx.engine().core_arc();
        let budget = CacheBudget::with_extra(core.accountant.cap() / 16, Some(self.free));
        csr.cache(&core, &budget);
        Ok(csr)
    }
}

/// Resolves element identifiers to dense indexes in ascending order, by a
/// merge with `ids` (module documentation): queries must not decrease.
struct Resolve<'a> {
    cur: Cursor<'a, u64>,
    /// The identifier at the cursor's last position, and its index.
    at: Option<(u64, u64)>,
}

impl<'a> Resolve<'a> {
    fn new(ids: &'a BlockArray<u64>) -> Resolve<'a> {
        Resolve {
            cur: ids.cursor(0),
            at: None,
        }
    }

    fn find(&mut self, id: u64) -> Result<Option<u64>, Error> {
        loop {
            match self.at {
                Some((x, i)) if x == id => return Ok(Some(i)),
                Some((x, _)) if x > id => return Ok(None),
                _ => {
                    let i = self.cur.position();
                    match self.cur.next_elem()? {
                        Some(x) => self.at = Some((x, i)),
                        None => return Ok(None),
                    }
                }
            }
        }
    }
}

/// Bytes of a batch of a stream merged ahead ([`ahead`]).
const AHEAD_BATCH: usize = 64 << 10;

/// `sorted`, whose buffers workspace `ws` holds, merged ahead on a thread
/// of its own when `workers` is above 1 and `ws` grants two batches; else
/// read directly (module documentation, Workers).
///
/// # Errors
///
/// A failure of the workspace other than a refusal.
fn ahead(
    mem: &mut Mem<'_>,
    hold: &mut Hold,
    sorted: Sorted,
    workers: usize,
    tasks: &crate::workers::Tasks,
) -> Result<Records, Error> {
    if workers > 1 {
        // PERF: the two batches come from the sort's workspace when it
        // grants them, else from the cap: a sort that filled its
        // workspace was read directly before, so its merge stayed on the
        // statement's thread (rmp #219 profile: 46 % of that thread on the
        // wiki-Talk prefix).
        let charged = mem.budget(&mut hold.ws).try_grow(2 * AHEAD_BATCH as u64)?;
        return Ok(
            match sorted.prefetch(mem.tx.engine(), AHEAD_BATCH, !charged, Some(tasks)) {
                Ok(p) => {
                    #[cfg(test)]
                    probe::used(1);
                    Records::Ahead(p)
                }
                Err(s) => Records::Direct(*s),
            },
        );
    }
    Ok(Records::Direct(sorted))
}

fn be(b: &[u8], at: usize) -> u64 {
    let mut x = [0u8; 8];
    x.copy_from_slice(&b[at..at + 8]);
    u64::from_be_bytes(x)
}

fn le(b: &[u8], at: usize) -> u64 {
    let mut x = [0u8; 8];
    x.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(x)
}

/// Builds the projection of graph `g` that `spec` describes on disk
/// (module documentation) with at most `read_concurrency` workers
/// (`readConcurrency`, FR-ALG-008), reserving its buffers from `mem`.
///
/// # Errors
///
/// 51N72 or 51N73 when the memory refuses a sort's minimum or a buffer;
/// 25N14 once the statement is stopped; storage errors, ENOSPC included;
/// an internal error for an adjacency entry without its pair.
pub(crate) fn build(
    mem: &mut Mem<'_>,
    g: &Graph,
    spec: &Spec,
    orientation: Orientation,
    read_concurrency: usize,
) -> Result<Any, Error> {
    // At most the pool's threads (module documentation, Workers).
    let workers = crate::workers::cap(read_concurrency);
    // One budget of tasks for every parallel stage of the build
    // (FR-ALG-008: at most `readConcurrency` threads at a time; rmp #241
    // DECISION 2231).
    let tasks = crate::workers::Tasks::new(workers);
    #[cfg(test)]
    probe::start(mem, read_concurrency);
    // The free part of the cap: the arrays held in memory while they fit
    // (FR-ALG-004, rmp #240 round 2 A8), the sorts past Q_op and the
    // caches past their budget (A5).
    let share = mem.free_share();
    let free: Arc<dyn FreeMem> = share.clone();
    let resident = Some(free.clone());
    let labels = tokens(mem, TokenKind::Label, spec.labels.as_ref());
    let types = tokens(mem, TokenKind::EdgeType, spec.types.as_ref());
    let key_of = |mem: &Mem<'_>, p: &String| mem.tx.engine().token_id(TokenKind::PropertyKey, p);
    let node_keys: Vec<Option<u64>> = spec.node_props.iter().map(|p| key_of(mem, p)).collect();
    let vector_keys: Vec<Option<u64>> = spec.vector_props.iter().map(|p| key_of(mem, p)).collect();
    let edge_keys: Vec<Option<u64>> = spec.edge_props.iter().map(|p| key_of(mem, p)).collect();
    let mut dir = mem.tx.engine().spill_dir(PROJ_KIND);

    // Nodes, in identifier order.
    let writers = 1 + node_keys.len() + 2 * vector_keys.len() + 2 * usize::from(spec.node_labels);
    mem.grow(writers * ARRAY_WRITER_MEMORY)?;
    let mut ids = ArrayWriter::<u64>::resident(&mut dir, "ids", resident.as_ref())?;
    let mut node_props = node_keys
        .iter()
        .map(|_| ArrayWriter::<f64>::resident(&mut dir, "node", resident.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    let (mut label_row, mut label_col) = (
        ArrayWriter::<u64>::resident(&mut dir, "label-row", resident.as_ref())?,
        ArrayWriter::<u64>::resident(&mut dir, "label-col", resident.as_ref())?,
    );
    let mut vectors = vector_keys
        .iter()
        .map(|_| {
            Ok::<_, Error>((
                ArrayWriter::<u64>::resident(&mut dir, "vec-row", resident.as_ref())?,
                ArrayWriter::<f64>::resident(&mut dir, "vec-val", resident.as_ref())?,
                true,
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let decode =
        labels.is_some() || !node_keys.is_empty() || !vector_keys.is_empty() || spec.node_labels;
    // PERF: the records are decoded and filtered on the workers (rmp
    // #219 profile: 25 % of the statement's thread on Portal co-award);
    // the arrays are written here, in tree order.
    let row = |k: &[u8], v: &[u8]| -> Result<Option<NodeRow>, Error> {
        let id = element_of(k).ok_or_else(|| corrupt("a malformed node key"))?;
        let mut r = NodeRow {
            id,
            props: Vec::new(),
            vectors: Vec::new(),
            labels: Vec::new(),
        };
        if decode {
            let (ls, ps) = record::decode(v).ok_or_else(|| corrupt("a malformed node record"))?;
            if let Some(want) = &labels
                && !ls.iter().any(|l| want.contains(l))
            {
                return Ok(None);
            }
            let prop = |key: &Option<u64>| {
                key.and_then(|key| ps.iter().find(|(p, _)| *p == key).map(|(_, x)| x))
            };
            r.props = node_keys.iter().map(|key| number(prop(key))).collect();
            r.vectors = vector_keys
                .iter()
                .map(|key| match prop(key) {
                    Some(x @ (Value::Int(_) | Value::Float(_))) => {
                        VectorValue::Scalar(number(Some(x)))
                    }
                    Some(Value::List(xs)) => {
                        VectorValue::List(xs.iter().map(|x| number(Some(x))).collect())
                    }
                    _ => VectorValue::None,
                })
                .collect();
            if spec.node_labels {
                r.labels = ls;
            }
        }
        Ok(Some(r))
    };
    // The label path (rmp #228): the node identifiers of the label
    // lookup index, then each node's record and adjacency by key.
    let by_label = match &labels {
        Some(want) => label_index(mem, g, want, workers)?,
        None => None,
    };
    #[cfg(test)]
    LABEL_PATH.with(|c| c.set(by_label.is_some()));
    // The nodes the label path keeps, in identifier order: its adjacency
    // ranges.
    let mut kept: Vec<u64> = Vec::new();
    let mut put = |r: Option<NodeRow>| -> Result<(), Error> {
        let Some(r) = r else {
            return Ok(());
        };
        for (arr, x) in node_props.iter_mut().zip(&r.props) {
            arr.push(*x)?;
        }
        for ((row, val, scalar), x) in vectors.iter_mut().zip(&r.vectors) {
            row.push(val.len())?;
            match x {
                VectorValue::Scalar(x) => val.push(*x)?,
                VectorValue::List(xs) => {
                    *scalar = false;
                    for x in xs {
                        val.push(*x)?;
                    }
                }
                VectorValue::None => {}
            }
        }
        if spec.node_labels {
            label_row.push(label_col.len())?;
            for l in r.labels {
                label_col.push(l)?;
            }
        }
        Ok(ids.push(r.id)?)
    };
    match (&by_label, &labels) {
        (Some(index), Some(want)) => {
            kept = label_ids(mem, g, *index, want)?;
            let mut at = 0;
            for i in 0..kept.len() {
                mem.st.tick()?;
                let id = kept[i];
                let key = element_key(id);
                let Some(v) = mem.tx.get(g.nodes, &key)? else {
                    continue;
                };
                let r = row(&key, &v)?;
                if r.is_some() {
                    kept[at] = id;
                    at += 1;
                }
                put(r)?;
            }
            kept.truncate(at);
        }
        _ => {
            let node_workers = if decode { workers } else { 1 };
            scan_map(mem, g.nodes, node_workers, &tasks, row, &mut put)?;
        }
    }
    if spec.node_labels {
        label_row.push(label_col.len())?;
    }
    let vectors = vectors
        .into_iter()
        .map(|(mut row, val, scalar)| {
            row.push(val.len())?;
            Ok::<_, Error>(DiskVectors {
                row: row.finish()?,
                val: val.finish()?,
                scalar,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let node_props = node_props
        .into_iter()
        .map(ArrayWriter::finish)
        .collect::<Result<Vec<_>, _>>()?;
    let (label_row, label_col) = (label_row.finish()?, label_col.finish()?);
    let ids = ids.finish()?;
    let n = ids.len() as usize;
    // What the computation needs per node afterwards stays free (A8).
    share.keep_more((n as u64).saturating_mul(STATE_PER_NODE));
    let small = u32::try_from(n).is_ok();

    // Adjacency entries with their dense node, sorted by neighbour and
    // sequence number. A record: key `nbr ‖ seq`, value `dir ‖ u ‖ edge ‖
    // type`.
    mem.grow(2 * BLOCK)?;
    let mut by_nbr = RunSort::with_tasks(mem, &tasks, &free);
    let mut seq = 0u64;
    {
        let mut nodes = Resolve::new(&ids);
        let mut entry = |mem: &mut Mem<'_>, k: &[u8]| -> Result<(), Error> {
            let a = decode_adj(k).ok_or_else(|| corrupt("a malformed adjacency key"))?;
            if types.as_ref().is_some_and(|t| !t.contains(&a.ty)) {
                return Ok(());
            }
            let Some(u) = nodes.find(a.node)? else {
                return Ok(());
            };
            // The arrays the entry belongs to (module documentation,
            // Undirected edges).
            let sides: &[u8] = match a.dir {
                OUT => &[OUT],
                IN => &[IN],
                _ if orientation != Orientation::Undirected => &[OUT, IN],
                _ => match a.node.cmp(&a.nbr) {
                    std::cmp::Ordering::Less => &[OUT],
                    std::cmp::Ordering::Equal => &[OUT, IN],
                    std::cmp::Ordering::Greater => &[IN],
                },
            };
            for &side in sides {
                let mut key = [0u8; 16];
                key[..8].copy_from_slice(&a.nbr.to_be_bytes());
                key[8..].copy_from_slice(&seq.to_be_bytes());
                let mut value = [0u8; 25];
                value[0] = side;
                value[1..9].copy_from_slice(&u.to_le_bytes());
                value[9..17].copy_from_slice(&a.edge.to_le_bytes());
                value[17..].copy_from_slice(&a.ty.to_le_bytes());
                seq += 1;
                by_nbr.push(mem, &key, &value)?;
            }
            Ok(())
        };
        if by_label.is_some() {
            // Each kept node's entries, by direction and type when the
            // projection names types: ranges in key order, so the
            // entries come in the order of the whole-tree scan, less the
            // entries it would drop.
            let mut chunk = Chunk::default();
            for &u in &kept {
                for (lo, hi) in adj_ranges(u, types.as_ref()) {
                    let mut from = lo;
                    loop {
                        let next = read_range(
                            mem,
                            ScanMode::Normal,
                            g.adj,
                            &from,
                            hi.as_deref(),
                            &mut chunk,
                        )?;
                        for (k, _) in chunk.entries() {
                            entry(mem, k)?;
                        }
                        match next {
                            Some(k) => from = k,
                            None => break,
                        }
                    }
                }
            }
        } else {
            scan_on(mem, g.adj, workers, &tasks, |mem, k, _| entry(mem, k))?;
        }
    }
    drop(kept);

    // The dense neighbour, by a merge with `ids`; then sorted by
    // direction and sequence number. A record: key `dir ‖ seq`, value
    // `u ‖ w ‖ edge ‖ type`.
    let (sorted, mut ws_nbr) = by_nbr.finish(mem)?;
    let records = sorted.len();
    let mut sorted = ahead(mem, &mut ws_nbr, sorted, workers, &tasks)?;
    let mut by_seq = RunSort::with_tasks(mem, &tasks, &free);
    // A record: an 8-byte header, a 9-byte key and a 32-byte value.
    by_seq.expect(records, records.saturating_mul(8 + 9 + 32));
    {
        let mut nbrs = Resolve::new(&ids);
        while let Some((k, v)) = sorted.next_record()? {
            mem.st.tick()?;
            let Some(w) = nbrs.find(be(k, 0))? else {
                continue;
            };
            let mut key = [0u8; 9];
            key[0] = v[0];
            key[1..].copy_from_slice(&k[8..16]);
            let mut value = [0u8; 32];
            value[..8].copy_from_slice(&v[1..9]);
            value[8..16].copy_from_slice(&w.to_le_bytes());
            value[16..].copy_from_slice(&v[9..25]);
            by_seq.push(mem, &key, &value)?;
        }
    }
    drop(sorted);
    drop(ws_nbr);

    // The forward rows from OUT entries and the reverse rows from IN
    // entries, in sequence order; each entry's position, by edge, to the
    // next sort: key `edge ‖ way ‖ side`, value `position`. The way, 1 from
    // the higher to the lower node, tells apart the two forward and the two
    // reverse entries that an undirected edge can have.
    let (sorted, mut ws_seq) = by_seq.finish(mem)?;
    let records = sorted.len();
    let mut sorted = ahead(mem, &mut ws_seq, sorted, workers, &tasks)?;
    mem.grow(7 * ARRAY_WRITER_MEMORY)?;
    let mut fwd_row = ArrayWriter::<u64>::resident(&mut dir, "fwd-row", resident.as_ref())?;
    let mut rev_row = ArrayWriter::<u64>::resident(&mut dir, "rev-row", resident.as_ref())?;
    let mut fwd_small = ArrayWriter::<u32>::resident(&mut dir, "fwd-col", resident.as_ref())?;
    let mut fwd_large = ArrayWriter::<u64>::resident(&mut dir, "fwd-col", resident.as_ref())?;
    let mut rev_small = ArrayWriter::<u32>::resident(&mut dir, "rev-col", resident.as_ref())?;
    let mut rev_large = ArrayWriter::<u64>::resident(&mut dir, "rev-col", resident.as_ref())?;
    let mut edge_ids = ArrayWriter::<u64>::resident(&mut dir, "edge-ids", resident.as_ref())?;
    let mut edge_types = ArrayWriter::<u64>::resident(&mut dir, "edge-types", resident.as_ref())?;
    let mut by_edge = RunSort::with_tasks(mem, &tasks, &free);
    // A record: an 8-byte header, a 9-byte key and an 8-byte value.
    by_edge.expect(records, records.saturating_mul(8 + 9 + 8));
    let (mut fwd_len, mut rev_len) = (0u64, 0u64);
    while let Some((k, v)) = sorted.next_record()? {
        mem.st.tick()?;
        let (u, w, edge, ty) = (le(v, 0), le(v, 8), le(v, 16), le(v, 24));
        let out = k[0] == OUT;
        let (row, len) = if out {
            (&mut fwd_row, &mut fwd_len)
        } else {
            (&mut rev_row, &mut rev_len)
        };
        while row.len() <= u {
            row.push(*len)?;
        }
        match (out, small) {
            (true, true) => fwd_small.push(w as u32)?,
            (true, false) => fwd_large.push(w)?,
            (false, true) => rev_small.push(w as u32)?,
            (false, false) => rev_large.push(w)?,
        }
        if out {
            edge_ids.push(edge)?;
            if spec.edge_types {
                edge_types.push(ty)?;
            }
        }
        let mut key = [0u8; 9];
        key[..8].copy_from_slice(&edge.to_be_bytes());
        let (from, to) = if out { (u, w) } else { (w, u) };
        key[8] = u8::from(from > to) << 1 | u8::from(!out);
        by_edge.push(mem, &key, &len.to_le_bytes())?;
        *len += 1;
    }
    drop(sorted);
    drop(ws_seq);
    for (row, len) in [(&mut fwd_row, fwd_len), (&mut rev_row, rev_len)] {
        while row.len() <= n as u64 {
            row.push(len)?;
        }
    }
    if fwd_len != rev_len {
        return Err(corrupt("an edge without both adjacency entries"));
    }
    let m = fwd_len as usize;
    let (fwd_col, rev_col) = if small {
        drop((fwd_large, rev_large));
        (
            Cols::Small(fwd_small.finish()?),
            Cols::Small(rev_small.finish()?),
        )
    } else {
        drop((fwd_small, rev_small));
        (
            Cols::Large(fwd_large.finish()?),
            Cols::Large(rev_large.finish()?),
        )
    };
    let (fwd_row, rev_row) = (fwd_row.finish()?, rev_row.finish()?);
    let edge_ids = edge_ids.finish()?;
    let edge_types = edge_types.finish()?;

    // Each edge's forward and reverse positions with its properties, by
    // a merge with the edge tree; then sorted by side and position: key
    // `side ‖ position`, value `forward position ‖ properties` (side 1)
    // or `properties` (side 0).
    let (sorted, mut ws_edge) = by_edge.finish(mem)?;
    let pairs = sorted.len() / 2;
    let mut sorted = ahead(mem, &mut ws_edge, sorted, workers, &tasks)?;
    let k = edge_keys.len();
    let mut by_pos = RunSort::with_tasks(mem, &tasks, &free);
    {
        // Per pair, side 1: a header, a 9-byte key and `8 + 8k` bytes;
        // with properties, side 0 too: a header, a key and `8k` bytes.
        let props = 8 * k as u64;
        let (records, bytes) = if k > 0 {
            (2 * pairs, pairs.saturating_mul(2 * (8 + 9) + 8 + 2 * props))
        } else {
            (pairs, pairs.saturating_mul(8 + 9 + 8))
        };
        by_pos.expect(records, bytes);
    }
    {
        // The next pair of the sorted stream: (edge, forward, reverse).
        let next_pair = |sorted: &mut Records| -> Result<Option<(u64, u64, u64)>, Error> {
            let mut fwd: Option<((u64, u8), u64)> = None;
            loop {
                let Some((k, v)) = sorted.next_record()? else {
                    return Ok(None);
                };
                let edge = be(k, 0);
                let way = k[8] >> 1;
                if k[8] & 1 == 0 {
                    fwd = Some(((edge, way), le(v, 0)));
                    continue;
                }
                match fwd {
                    Some((e, f)) if e == (edge, way) => return Ok(Some((edge, f, le(v, 0)))),
                    _ => return Err(corrupt("an edge without both adjacency entries")),
                }
            }
        };
        let mut emit = |mem: &mut Mem<'_>, (_, f, r): (u64, u64, u64), props: &[f64]| {
            let mut key = [0u8; 9];
            key[1..].copy_from_slice(&f.to_be_bytes());
            let mut value = Vec::with_capacity(8 + 8 * props.len());
            for x in props {
                value.extend_from_slice(&x.to_bits().to_le_bytes());
            }
            if k > 0 {
                by_pos.push(mem, &key, &value)?;
            }
            key[0] = 1;
            key[1..].copy_from_slice(&r.to_be_bytes());
            let mut value2 = f.to_le_bytes().to_vec();
            value2.extend_from_slice(&value);
            by_pos.push(mem, &key, &value2)
        };
        let nan = vec![f64::NAN; k];
        let mut pending = next_pair(&mut sorted)?;
        let mut props = vec![f64::NAN; k];
        let edge_props = |v: &[u8], props: &mut [f64]| -> Result<(), Error> {
            let e = decode_edge(v).ok_or_else(|| corrupt("a malformed edge record"))?;
            for (x, key) in props.iter_mut().zip(&edge_keys) {
                *x = number(
                    key.and_then(|key| e.props.iter().find(|(p, _)| *p == key).map(|(_, x)| x)),
                );
            }
            Ok(())
        };
        if k > 0 && by_label.is_some() {
            // The label path reads each projected edge's record by key,
            // in identifier order, as the edge-tree scan meets them.
            while let Some(p) = pending {
                mem.st.tick()?;
                match mem.tx.get(g.edges, &element_key(p.0))? {
                    Some(v) => {
                        edge_props(&v, &mut props)?;
                        emit(mem, p, &props)?;
                    }
                    None => emit(mem, p, &nan)?,
                }
                pending = next_pair(&mut sorted)?;
            }
        } else if k > 0 {
            scan_on(mem, g.edges, workers, &tasks, |mem, key, v| {
                let id = element_of(key).ok_or_else(|| corrupt("a malformed edge key"))?;
                while let Some(p) = pending
                    && p.0 < id
                {
                    emit(mem, p, &nan)?;
                    pending = next_pair(&mut sorted)?;
                }
                if pending.is_some_and(|p| p.0 == id) {
                    edge_props(v, &mut props)?;
                }
                while let Some(p) = pending
                    && p.0 == id
                {
                    emit(mem, p, &props)?;
                    pending = next_pair(&mut sorted)?;
                }
                Ok(())
            })?;
        }
        while let Some(p) = pending {
            mem.st.tick()?;
            emit(mem, p, &nan)?;
            pending = next_pair(&mut sorted)?;
        }
    }
    drop(sorted);
    drop(ws_edge);

    // `rev_slot` and the property arrays, by position.
    let (sorted, mut ws_pos) = by_pos.finish(mem)?;
    let mut sorted = ahead(mem, &mut ws_pos, sorted, workers, &tasks)?;
    mem.grow((1 + 2 * k) * ARRAY_WRITER_MEMORY)?;
    let mut rev_slot = ArrayWriter::<u64>::resident(&mut dir, "rev-slot", resident.as_ref())?;
    let mut fwd_props = (0..k)
        .map(|_| ArrayWriter::<f64>::resident(&mut dir, "edge", resident.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    let mut rev_props = (0..k)
        .map(|_| ArrayWriter::<f64>::resident(&mut dir, "edge-rev", resident.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    while let Some((key, v)) = sorted.next_record()? {
        mem.st.tick()?;
        let pos = be(key, 1);
        if key[0] == 0 {
            if pos != fwd_props[0].len() {
                return Err(corrupt("an edge without both adjacency entries"));
            }
            for (i, w) in fwd_props.iter_mut().enumerate() {
                w.push(f64::from_bits(le(v, 8 * i)))?;
            }
        } else {
            if pos != rev_slot.len() {
                return Err(corrupt("an edge without both adjacency entries"));
            }
            rev_slot.push(le(v, 0))?;
            for (i, w) in rev_props.iter_mut().enumerate() {
                w.push(f64::from_bits(le(v, 8 + 8 * i)))?;
            }
        }
    }
    drop(sorted);
    drop(ws_pos);
    if rev_slot.len() != m as u64 || fwd_props.first().is_some_and(|w| w.len() != m as u64) {
        return Err(corrupt("an edge without both adjacency entries"));
    }
    let finish = |ws: Vec<ArrayWriter<f64>>| {
        ws.into_iter()
            .map(ArrayWriter::finish)
            .collect::<Result<Vec<_>, _>>()
    };
    let mut parts = Parts {
        n,
        m,
        ids,
        fwd_row,
        fwd_col,
        rev_row,
        rev_col,
        edge_ids,
        rev_slot: rev_slot.finish()?,
        edge_props: finish(fwd_props)?,
        rev_props: finish(rev_props)?,
        node_props,
        edge_types,
        label_row,
        label_col,
        vectors,
        orientation,
    };
    // The arrays' caches of verified blocks share a sixteenth of the cap,
    // the share of an operator workspace (rmp #218), and past it blocks
    // the cap has free memory for (rmp #240 round 2: 153 read its 7.1 MB
    // of arrays 13.7 times over at cap 64 MiB with 40 MB free, FINDING
    // 2238). Arrays held in memory need no cache.
    let core = mem.tx.engine().core_arc();
    let budget = CacheBudget::with_extra(core.accountant.cap() / 16, Some(free));
    parts.cache(&core, &budget);
    #[cfg(test)]
    probe::finish(&tasks, parts.placement());
    Ok(if small {
        Any::Small(parts.into_projection())
    } else {
        Any::Large(parts.into_projection())
    })
}

/// The build-worker probe (FR-ALG-008 acceptance; tests): per database
/// (its location, as the scheduler's probe keys a run), the
/// `readConcurrency` the last build received, the most worker tasks one
/// scan ran at once (the parts the memory lowers) and the most worker
/// tasks one parallel part of its builds ran at once: a parallel scan's tasks
/// (at most its ranges), the chunk tasks of [`scan_map`], a sort's parts
/// ([`crate::storage::sort::take_parts`]), and the merge of a sort ahead
/// of its reader, which counts one. The parts overlap in time (module
/// documentation, Workers); each is bounded on its own.
#[cfg(test)]
pub(crate) mod probe {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, PoisonError};

    use super::Mem;

    /// What the builds of one database used.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct Build {
        /// The `readConcurrency` of the last build.
        pub(crate) requested: usize,
        /// The most worker tasks of one parallel part.
        pub(crate) workers: usize,
        /// The most worker tasks of one scan: the parts whose buffers
        /// grow with the workers, so that the memory lowers them.
        pub(crate) scans: usize,
        /// The builds.
        pub(crate) builds: usize,
        /// The most tasks of the last build out at once, across all its
        /// stages (its task budget's peak; rmp #241 DECISION 2231).
        pub(crate) peak: usize,
        /// The last build's non-empty arrays held in memory, and on disk
        /// (rmp #240 round 2 A8).
        pub(crate) resident: usize,
        pub(crate) on_disk: usize,
    }

    static BUILDS: Mutex<BTreeMap<String, Build>> = Mutex::new(BTreeMap::new());

    std::thread_local! {
        static KEY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    /// A build of `mem`'s database with `requested` starts on this thread.
    pub(crate) fn start(mem: &Mem<'_>, requested: usize) {
        let key = mem.tx.engine().core().location.display().to_string();
        crate::storage::sort::take_parts();
        let mut m = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
        let b = m.entry(key.clone()).or_default();
        b.requested = requested;
        b.builds += 1;
        KEY.with(|k| *k.borrow_mut() = Some(key));
    }

    /// A parallel part of this thread's build ran `workers` tasks.
    pub(crate) fn used(workers: usize) {
        KEY.with(|k| {
            if let Some(key) = &*k.borrow() {
                let mut m = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
                let b = m.entry(key.clone()).or_default();
                b.workers = b.workers.max(workers);
            }
        });
    }

    /// A scan of this thread's build ran `workers` tasks.
    pub(crate) fn used_scan(workers: usize) {
        used(workers);
        KEY.with(|k| {
            if let Some(key) = &*k.borrow() {
                let mut m = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
                let b = m.entry(key.clone()).or_default();
                b.scans = b.scans.max(workers);
            }
        });
    }

    /// This thread's build ends: its sorts' parts, its task budget's
    /// peak and where its arrays are are recorded.
    pub(crate) fn finish(tasks: &crate::workers::Tasks, (resident, on_disk): (usize, usize)) {
        used(crate::storage::sort::take_parts());
        KEY.with(|k| {
            if let Some(key) = &*k.borrow() {
                let mut m = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
                let b = m.entry(key.clone()).or_default();
                b.peak = tasks.peak();
                b.resident = resident;
                b.on_disk = on_disk;
            }
        });
        KEY.with(|k| *k.borrow_mut() = None);
    }

    /// What the builds of database `key` used since the last call, which
    /// clears it.
    pub(crate) fn take(key: &str) -> Option<Build> {
        BUILDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
    }
}

#[cfg(test)]
std::thread_local! {
    /// Whether the last build on this thread took the label path (tests).
    pub(crate) static LABEL_PATH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A projection reads its nodes through the label lookup index when the
/// labels it selects hold at most 1/(this × workers) of the graph's nodes
/// (rmp #228; module documentation, Label path). The label path reads on
/// one thread, the scans on the workers: on Portal BASE co-award (the
/// `Awardee` nodes) the label path took 205-217 ms at every
/// `concurrency`, the parallel scans 650 / 178 / 140 / 116 ms at 1 / 4 / 8
/// / 16 workers (rmp #219 and #228 FINDINGs), so the label path pays below
/// a share of about 1/(3 × workers) of that graph's nodes.
const LABEL_PATH_SHARE: u64 = 3;

/// The node label lookup index the build reads `want`'s nodes through
/// (module documentation, Label path): an ONLINE node lookup index of
/// `g`, when the statistics give `want` at most 1/([`LABEL_PATH_SHARE`] ×
/// `workers`) of the node count (the sum of the label counts); `None` for
/// the scans of the whole trees.
///
/// # Errors
///
/// Storage errors reading the index definitions.
fn label_index(
    mem: &mut Mem<'_>,
    g: &Graph,
    want: &BTreeSet<u64>,
    workers: usize,
) -> Result<Option<u64>, Error> {
    if want.is_empty() {
        return Ok(None);
    }
    let (selected, total) = {
        let stats = mem.tx.engine().core().catalog.stats();
        let mut selected = 0u64;
        let mut total = 0u64;
        for (k, c) in stats.counts() {
            if let StatKey::Nodes { graph, label } = k
                && *graph == g.id
            {
                total = total.saturating_add(*c);
                if want.contains(label) {
                    selected = selected.saturating_add(*c);
                }
            }
        }
        (selected, total)
    };
    if selected
        .saturating_mul(LABEL_PATH_SHARE)
        .saturating_mul(workers as u64)
        > total
    {
        return Ok(None);
    }
    Ok(mem
        .tx
        .schema_defs(g.id)?
        .into_iter()
        .find(|d| {
            d.kind == SchemaKind::Lookup
                && d.entity == Entity::Node
                && d.state == crate::index::State::Online
        })
        .map(|d| d.id))
}

/// The identifiers of the nodes with a label of `want`, through the node
/// lookup index `index`, sorted and once each; the vector is charged to
/// the run as it grows.
///
/// # Errors
///
/// 51N72 or 51N73 for the vector; storage errors.
fn label_ids(
    mem: &mut Mem<'_>,
    g: &Graph,
    index: u64,
    want: &BTreeSet<u64>,
) -> Result<Vec<u64>, Error> {
    let mut out: Vec<u64> = Vec::new();
    let mut own = None;
    for &label in want {
        let lo = label.to_be_bytes().to_vec();
        let hi = label.checked_add(1).map(|l| l.to_be_bytes().to_vec());
        let mut from = lo;
        loop {
            mem.check_now()?;
            let (ids, next) =
                mem.tx
                    .index_scan_chunk(g, index, &from, hi.as_deref(), SCAN_CHUNK, &mut own)?;
            mem.grow(ids.len() * size_of::<u64>())?;
            out.extend(ids);
            match next {
                Some(k) => from = k,
                None => break,
            }
        }
    }
    if want.len() > 1 {
        out.sort_unstable();
        out.dedup();
    }
    Ok(out)
}

/// The adjacency key ranges of node `u`, `[lo, hi)`: its whole prefix, or
/// one per direction and type of `types`, in key order (`adj_key`: node,
/// direction, type, neighbour, edge).
fn adj_ranges(u: u64, types: Option<&BTreeSet<u64>>) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let node = u.to_be_bytes();
    match types {
        None => vec![(
            node.to_vec(),
            u.checked_add(1).map(|x| x.to_be_bytes().to_vec()),
        )],
        Some(ts) => {
            let mut out = Vec::with_capacity(3 * ts.len());
            for dir in [OUT, IN, UND] {
                for &t in ts {
                    let mut lo = node.to_vec();
                    lo.push(dir);
                    lo.extend_from_slice(&t.to_be_bytes());
                    let hi = match t.checked_add(1) {
                        Some(t1) => {
                            let mut h = node.to_vec();
                            h.push(dir);
                            h.extend_from_slice(&t1.to_be_bytes());
                            h
                        }
                        None => {
                            let mut h = node.to_vec();
                            h.push(dir + 1);
                            h
                        }
                    };
                    out.push((lo, Some(hi)));
                }
            }
            out
        }
    }
}

/// The arrays of a projection before their index type is chosen.
struct Parts {
    n: usize,
    m: usize,
    ids: BlockArray<u64>,
    fwd_row: BlockArray<u64>,
    fwd_col: Cols,
    rev_row: BlockArray<u64>,
    rev_col: Cols,
    edge_ids: BlockArray<u64>,
    rev_slot: BlockArray<u64>,
    edge_props: Vec<BlockArray<f64>>,
    rev_props: Vec<BlockArray<f64>>,
    node_props: Vec<BlockArray<f64>>,
    edge_types: BlockArray<u64>,
    label_row: BlockArray<u64>,
    label_col: BlockArray<u64>,
    vectors: Vec<DiskVectors>,
    orientation: Orientation,
}

impl Cols {
    fn cache(&mut self, core: &Arc<Core>, budget: &Arc<CacheBudget>) {
        match self {
            Cols::Small(a) => a.cache(core.clone(), budget.clone()),
            Cols::Large(a) => a.cache(core.clone(), budget.clone()),
        }
    }
}

impl Parts {
    /// The non-empty arrays held in memory, and on disk (tests).
    #[cfg(test)]
    fn placement(&self) -> (usize, usize) {
        let mut out = (0, 0);
        let mut count = |empty: bool, resident: bool| {
            if !empty {
                if resident {
                    out.0 += 1;
                } else {
                    out.1 += 1;
                }
            }
        };
        for a in [
            &self.ids,
            &self.fwd_row,
            &self.rev_row,
            &self.edge_ids,
            &self.rev_slot,
            &self.edge_types,
            &self.label_row,
            &self.label_col,
        ] {
            count(a.is_empty(), a.is_resident());
        }
        for a in self
            .edge_props
            .iter()
            .chain(&self.rev_props)
            .chain(&self.node_props)
        {
            count(a.is_empty(), a.is_resident());
        }
        for c in [&self.fwd_col, &self.rev_col] {
            match c {
                Cols::Small(a) => count(a.is_empty(), a.is_resident()),
                Cols::Large(a) => count(a.is_empty(), a.is_resident()),
            }
        }
        out
    }

    /// Keeps the verified blocks of every array within `budget` (module
    /// documentation, Reading).
    fn cache(&mut self, core: &Arc<Core>, budget: &Arc<CacheBudget>) {
        for a in [
            &mut self.ids,
            &mut self.fwd_row,
            &mut self.rev_row,
            &mut self.edge_ids,
            &mut self.rev_slot,
            &mut self.edge_types,
            &mut self.label_row,
            &mut self.label_col,
        ] {
            a.cache(core.clone(), budget.clone());
        }
        for a in self
            .edge_props
            .iter_mut()
            .chain(&mut self.rev_props)
            .chain(&mut self.node_props)
        {
            a.cache(core.clone(), budget.clone());
        }
        self.fwd_col.cache(core, budget);
        self.rev_col.cache(core, budget);
        for v in &mut self.vectors {
            v.row.cache(core.clone(), budget.clone());
            v.val.cache(core.clone(), budget.clone());
        }
    }

    fn into_projection<I>(self) -> DiskProjection<I> {
        DiskProjection {
            n: self.n,
            m: self.m,
            ids: self.ids,
            fwd_row: self.fwd_row,
            fwd_col: self.fwd_col,
            rev_row: self.rev_row,
            rev_col: self.rev_col,
            edge_ids: self.edge_ids,
            rev_slot: self.rev_slot,
            edge_props: self.edge_props,
            rev_props: self.rev_props,
            node_props: self.node_props,
            edge_types: self.edge_types,
            label_row: self.label_row,
            label_col: self.label_col,
            vectors: self.vectors,
            orientation: self.orientation,
            sticky: Arc::default(),
            _i: PhantomData,
        }
    }
}

/// One side of a node's edges: targets, their forward positions and
/// weights, through an inline buffer (module documentation).
#[derive(Debug, Clone)]
pub(crate) struct Side<'a, I> {
    p: &'a DiskProjection<I>,
    /// The reverse array (else the forward one).
    rev: bool,
    /// Weights are read into the buffer.
    weights: bool,
    /// The next position to read and the end of the node's entries.
    pos: u64,
    end: u64,
    /// The position of `col[0]`.
    base: u64,
    col: [u64; BUF],
    slot: [u64; BUF],
    w: [f64; BUF],
    at: usize,
    len: usize,
    /// The entries `at .. len`, in place in the arrays' caches instead of
    /// in the buffers, when every array read has its blocks in its cache
    /// (rmp #240: the copies of 32 entries per refill took 25 % of
    /// PageRank's rounds).
    run: Option<SideRun<'a>>,
}

/// Entries of a [`Side`] in place: targets, forward positions of reverse
/// entries, weights.
#[derive(Debug, Clone, Copy)]
struct SideRun<'a> {
    col: ColRun<'a>,
    slot: Option<&'a [u64]>,
    w: Option<&'a [f64]>,
}

/// Targets in place, of either width ([`Cols`]).
#[derive(Debug, Clone, Copy)]
enum ColRun<'a> {
    Small(&'a [u32]),
    Large(&'a [u64]),
}

impl ColRun<'_> {
    fn len(&self) -> usize {
        match self {
            ColRun::Small(x) => x.len(),
            ColRun::Large(x) => x.len(),
        }
    }

    fn truncate(self, n: usize) -> Self {
        match self {
            ColRun::Small(x) => ColRun::Small(&x[..n]),
            ColRun::Large(x) => ColRun::Large(&x[..n]),
        }
    }

    fn get(&self, i: usize) -> u64 {
        match self {
            ColRun::Small(x) => u64::from(x[i]),
            ColRun::Large(x) => x[i],
        }
    }
}

impl Cols {
    /// Targets `start ..` in place ([`BlockArray::cached_run`]).
    fn cached_run(
        &self,
        start: u64,
        max: usize,
    ) -> Result<Option<ColRun<'_>>, crate::storage::error::Error> {
        Ok(match self {
            Cols::Small(a) => a.cached_run(start, max)?.map(ColRun::Small),
            Cols::Large(a) => a.cached_run(start, max)?.map(ColRun::Large),
        })
    }
}

impl<'a, I: IndexType> Side<'a, I> {
    fn new(p: &'a DiskProjection<I>, rev: bool, v: usize, weights: bool) -> Side<'a, I> {
        let (pos, end) = p.range(rev, v);
        Side {
            p,
            rev,
            weights: weights && !p.edge_props.is_empty(),
            pos,
            end,
            base: pos,
            col: [0; BUF],
            slot: [0; BUF],
            w: [1.0; BUF],
            at: 0,
            len: 0,
            run: None,
        }
    }

    /// Starts over on the entries `pos .. end` of one array.
    fn restart(&mut self, rev: bool, pos: u64, end: u64) {
        self.rev = rev;
        self.pos = pos;
        self.end = end;
        self.base = pos;
        self.at = 0;
        self.len = 0;
        self.run = None;
    }

    fn remaining(&self) -> usize {
        self.len - self.at + (self.end - self.pos) as usize
    }

    /// Reads the next entries into the buffer; `false` at the end or on
    /// an error, which is kept (module documentation).
    fn refill(&mut self) -> bool {
        let left = (self.end - self.pos) as usize;
        if left == 0 {
            return false;
        }
        let p = self.p;
        let run = match self.cached_run(left) {
            Ok(run) => run,
            Err(e) => {
                p.sticky.fail(e.into());
                self.pos = self.end;
                self.len = 0;
                self.at = 0;
                self.run = None;
                return false;
            }
        };
        if let Some(run) = run {
            let n = run.col.len();
            self.run = Some(run);
            self.base = self.pos;
            self.pos += n as u64;
            self.len = n;
            self.at = 0;
            return true;
        }
        self.run = None;
        let n = left.min(BUF);
        let r = (|| -> Result<(), Error> {
            let cols = if self.rev { &p.rev_col } else { &p.fwd_col };
            cols.read(self.pos, &mut self.col[..n])?;
            if self.rev {
                p.rev_slot.read(self.pos, &mut self.slot[..n])?;
            }
            if self.weights {
                let w = if self.rev {
                    &p.rev_props[0]
                } else {
                    &p.edge_props[0]
                };
                w.read(self.pos, &mut self.w[..n])?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            p.sticky.fail(e);
            self.pos = self.end;
            self.len = 0;
            self.at = 0;
            return false;
        }
        self.base = self.pos;
        self.pos += n as u64;
        self.len = n;
        self.at = 0;
        true
    }

    /// The next `left` entries at most, in place, when every array read
    /// has them in its cache: up to the end of the first block that ends.
    fn cached_run(&self, left: usize) -> Result<Option<SideRun<'a>>, crate::storage::error::Error> {
        let p = self.p;
        let cols = if self.rev { &p.rev_col } else { &p.fwd_col };
        let Some(mut col) = cols.cached_run(self.pos, left)? else {
            return Ok(None);
        };
        let mut n = col.len();
        let slot = if self.rev {
            let Some(s) = p.rev_slot.cached_run(self.pos, n)? else {
                return Ok(None);
            };
            n = n.min(s.len());
            Some(s)
        } else {
            None
        };
        let w = if self.weights {
            let a = if self.rev {
                &p.rev_props[0]
            } else {
                &p.edge_props[0]
            };
            let Some(w) = a.cached_run(self.pos, n)? else {
                return Ok(None);
            };
            n = n.min(w.len());
            Some(w)
        } else {
            None
        };
        col = col.truncate(n);
        Ok(Some(SideRun {
            col,
            slot: slot.map(|s| &s[..n]),
            w: w.map(|w| &w[..n]),
        }))
    }

    /// The next entry: the other end, the forward position and the weight.
    fn next_entry(&mut self) -> Option<(I, usize, f64)> {
        if self.at == self.len && !self.refill() {
            return None;
        }
        let i = self.at;
        self.at += 1;
        if let Some(r) = &self.run {
            let slot = match r.slot {
                Some(s) => s[i],
                None => self.base + i as u64,
            };
            let w = r.w.map_or(1.0, |w| w[i]);
            return Some((I::new(r.col.get(i) as usize), slot as usize, w));
        }
        let slot = if self.rev {
            self.slot[i]
        } else {
            self.base + i as u64
        };
        Some((I::new(self.col[i] as usize), slot as usize, self.w[i]))
    }
}

impl<I: IndexType> Iterator for Side<'_, I> {
    type Item = (I, usize);

    fn next(&mut self) -> Option<(I, usize)> {
        self.next_entry().map(|(t, s, _)| (t, s))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.remaining();
        (left, Some(left))
    }
}

/// The edges of a node in one direction of the run's orientation: each
/// other endpoint with the edge's forward position.
#[derive(Debug, Clone)]
pub(crate) struct Adj<'a, I> {
    side: Side<'a, I>,
    /// The second array of an undirected run: (reverse, start, end).
    second: Option<(bool, u64, u64)>,
}

impl<I: IndexType> Adj<'_, I> {
    /// Passes over the first `k` entries without reading them; on a new
    /// iterator only (nothing buffered yet).
    fn skip_first(&mut self, k: usize) {
        debug_assert!(self.side.at == self.side.len);
        let k = k as u64;
        let left = self.side.end - self.side.pos;
        if k <= left {
            self.side.pos += k;
            return;
        }
        self.side.pos = self.side.end;
        if let Some((_, pos, end)) = &mut self.second {
            *pos = (*pos + (k - left)).min(*end);
        }
    }

    fn next_entry(&mut self) -> Option<(I, usize, f64)> {
        loop {
            if let Some(e) = self.side.next_entry() {
                return Some(e);
            }
            let (rev, pos, end) = self.second.take()?;
            self.side.restart(rev, pos, end);
        }
    }
}

impl<I: IndexType> Iterator for Adj<'_, I> {
    type Item = (I, usize);

    fn next(&mut self) -> Option<(I, usize)> {
        self.next_entry().map(|(t, s, _)| (t, s))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.side.remaining() + self.second.map_or(0, |(_, a, b)| (b - a) as usize);
        (n, Some(n))
    }
}

/// The edges of a node with their weights ([`DiskProjection::out_w`]):
/// the other end, the forward position and the weight. The weight of a
/// reverse entry comes from the reverse-order property array, which holds
/// the forward array's value of the entry's forward position (module
/// documentation, Arrays).
#[derive(Debug, Clone)]
pub(crate) struct Weighted<'a, I>(Adj<'a, I>);

impl<I: IndexType> Iterator for Weighted<'_, I> {
    type Item = (I, usize, f64);

    fn next(&mut self) -> Option<(I, usize, f64)> {
        self.0.next_entry()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

/// The element identifiers of the nodes in dense order
/// ([`DiskProjection::ids`]).
pub(crate) struct Ids<'a> {
    cur: Cursor<'a, u64>,
    sticky: &'a Sticky,
}

impl Iterator for Ids<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        match self.cur.next_elem() {
            Ok(x) => x,
            Err(e) => {
                self.sticky.fail(e.into());
                None
            }
        }
    }
}

/// The values of an `f64` array in order ([`DiskProjection::edge_values`]).
pub(crate) struct Values<'a> {
    cur: Cursor<'a, f64>,
    sticky: &'a Sticky,
}

impl Iterator for Values<'_> {
    type Item = f64;

    fn next(&mut self) -> Option<f64> {
        match self.cur.next_elem() {
            Ok(x) => x,
            Err(e) => {
                self.sticky.fail(e.into());
                None
            }
        }
    }
}

impl<I: IndexType> DiskProjection<I> {
    /// The number of nodes.
    pub(crate) fn node_count(&self) -> usize {
        self.n
    }

    /// The number of edges (forward entries).
    pub(crate) fn edge_count(&self) -> usize {
        self.m
    }

    /// The first error of the projection's reads (module documentation).
    ///
    /// # Errors
    ///
    /// That error.
    pub(crate) fn check(&self) -> Result<(), Error> {
        self.sticky.check()
    }

    /// The projection's error cell, shared with its derived graphs.
    pub(crate) fn sticky_arc(&self) -> Arc<Sticky> {
        self.sticky.clone()
    }

    /// Keeps `e` as the projection's error, unless one is kept.
    pub(crate) fn fail(&self, e: impl Into<Error>) {
        self.sticky.fail(e.into());
    }

    /// `x`, or `default` with its error kept.
    fn ok<T>(&self, x: Result<T, crate::storage::error::Error>, default: T) -> T {
        x.unwrap_or_else(|e| {
            self.fail(e);
            default
        })
    }

    /// Blocks read by every array so far (design Q7 counters).
    #[cfg(test)]
    pub(crate) fn reads(&self) -> u64 {
        self.ids.reads()
            + self.fwd_row.reads()
            + self.fwd_col.reads()
            + self.rev_row.reads()
            + self.rev_col.reads()
            + self.edge_ids.reads()
            + self.rev_slot.reads()
            + self.edge_types.reads()
            + self.label_row.reads()
            + self.label_col.reads()
            + self
                .edge_props
                .iter()
                .chain(&self.rev_props)
                .chain(&self.node_props)
                .map(BlockArray::reads)
                .sum::<u64>()
    }

    /// The dense index of node element `id`, if projected: a binary search
    /// over `ids`.
    pub(crate) fn dense(&self, id: u64) -> Option<usize> {
        let (mut lo, mut hi) = (0u64, self.n as u64);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let x = match self.ids.get(mid) {
                Ok(x) => x,
                Err(e) => {
                    self.fail(e);
                    return None;
                }
            };
            match x.cmp(&id) {
                std::cmp::Ordering::Equal => return Some(mid as usize),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    /// The element identifier of node `v`.
    pub(crate) fn id(&self, v: usize) -> u64 {
        self.ok(self.ids.get(v as u64), 0)
    }

    /// The element identifiers of the nodes, in dense order.
    pub(crate) fn ids(&self) -> Ids<'_> {
        Ids {
            cur: self.ids.cursor(0),
            sticky: &self.sticky,
        }
    }

    /// The element identifiers of the nodes in memory, reserved from `mem`
    /// (the rows of a one-float-per-node output).
    ///
    /// # Errors
    ///
    /// As [`DiskProjection::node_values`].
    pub(crate) fn ids_vec(&self, mem: &mut Mem<'_>) -> Result<Vec<u64>, Error> {
        let mut out = mem.vec(self.n, 0u64)?;
        self.ids.read(0, &mut out)?;
        Ok(out)
    }

    /// The fingerprint of the projection for the stream-output oracle
    /// (`super::oracle`): the hash of commit `57c9f23` over the same
    /// arrays, in the same order.
    ///
    /// The arrays are read in chunks of [`FINGERPRINT_CHUNK`] elements, so
    /// that the oracle's heap does not grow with the projection (rmp #96:
    /// whole-array copies took 8 bytes per edge, uncharged).
    #[cfg(test)]
    pub(crate) fn fingerprint(&self) -> u64 {
        fn each(
            h: &mut super::oracle::Fnv,
            len: u64,
            mut read: impl FnMut(u64, &mut [u64]) -> Result<(), Error>,
        ) {
            let mut buf = [0u64; FINGERPRINT_CHUNK];
            let mut start = 0;
            while start < len {
                let k = (len - start).min(FINGERPRINT_CHUNK as u64) as usize;
                read(start, &mut buf[..k]).expect("a readable array");
                for x in &buf[..k] {
                    h.u64(*x);
                }
                start += k as u64;
            }
        }
        fn floats(h: &mut super::oracle::Fnv, a: &BlockArray<f64>) {
            let mut f = [0f64; FINGERPRINT_CHUNK];
            each(h, a.len(), |start, out| {
                let f = &mut f[..out.len()];
                a.read(start, f)?;
                for (o, x) in out.iter_mut().zip(f.iter()) {
                    *o = x.to_bits();
                }
                Ok(())
            });
        }
        fn ints(h: &mut super::oracle::Fnv, a: &BlockArray<u64>) {
            each(h, a.len(), |start, out| Ok(a.read(start, out)?));
        }
        let mut h = super::oracle::Fnv::default();
        ints(&mut h, &self.ids);
        h.u64(u64::MAX);
        ints(&mut h, &self.fwd_row);
        each(&mut h, self.fwd_col.len(), |start, out| {
            self.fwd_col.read(start, out)
        });
        ints(&mut h, &self.edge_ids);
        for a in &self.edge_props {
            floats(&mut h, a);
        }
        for a in &self.node_props {
            floats(&mut h, a);
        }
        h.u64(self.orientation as u64);
        h.finish()
    }

    /// The entry range of node `v` in the reverse or forward array.
    fn range(&self, rev: bool, v: usize) -> (u64, u64) {
        let row = if rev { &self.rev_row } else { &self.fwd_row };
        let mut r = [0u64; 2];
        match row.read(v as u64, &mut r) {
            Ok(()) => (r[0], r[1]),
            Err(e) => {
                self.fail(e);
                (0, 0)
            }
        }
    }

    /// The forward edges of `v`, whatever the orientation: targets and
    /// forward positions.
    pub(crate) fn forward(&self, v: usize) -> Side<'_, I> {
        Side::new(self, false, v, false)
    }

    /// The reverse edges of `v`, whatever the orientation: sources and
    /// forward positions.
    pub(crate) fn reverse(&self, v: usize) -> Side<'_, I> {
        Side::new(self, true, v, false)
    }

    fn adj(&self, v: usize, outgoing: bool, weights: bool) -> Adj<'_, I> {
        let (first_rev, second) = match self.orientation {
            Orientation::Natural => (!outgoing, None),
            Orientation::Reverse => (outgoing, None),
            Orientation::Undirected => {
                let (a, b) = self.range(true, v);
                (false, Some((true, a, b)))
            }
        };
        Adj {
            side: Side::new(self, first_rev, v, weights),
            second,
        }
    }

    /// The outgoing edges of `v` in the run's orientation.
    pub(crate) fn out(&self, v: usize) -> Adj<'_, I> {
        self.adj(v, true, false)
    }

    /// The outgoing edges of `v` after its first `k`, in the order of
    /// [`DiskProjection::out`]: a depth-first search resumes a node's
    /// edges with it, reading none of the first `k` (rmp #222).
    pub(crate) fn out_from(&self, v: usize, k: usize) -> Adj<'_, I> {
        let mut a = self.out(v);
        a.skip_first(k);
        a
    }

    /// The incoming edges of `v` in the run's orientation.
    pub(crate) fn inc(&self, v: usize) -> Adj<'_, I> {
        self.adj(v, false, false)
    }

    /// The outgoing edges of `v` as [`DiskProjection::out`], each with its
    /// first edge property read in order with it, or 1.0 when `weighted`
    /// is false or no edge property is projected: the value of
    /// [`super::kernels::cost`] without a read per edge (rmp #240).
    pub(crate) fn out_w(&self, v: usize, weighted: bool) -> Weighted<'_, I> {
        Weighted(self.adj(v, true, weighted))
    }

    /// The incoming edges of `v` with their weights ([`DiskProjection::out_w`]).
    pub(crate) fn inc_w(&self, v: usize, weighted: bool) -> Weighted<'_, I> {
        Weighted(self.adj(v, false, weighted))
    }

    /// The number of outgoing edges of `v` in the run's orientation.
    pub(crate) fn out_degree(&self, v: usize) -> usize {
        let fwd = || {
            let (a, b) = self.range(false, v);
            (b - a) as usize
        };
        let rev = || {
            let (a, b) = self.range(true, v);
            (b - a) as usize
        };
        match self.orientation {
            Orientation::Natural => fwd(),
            Orientation::Reverse => rev(),
            Orientation::Undirected => fwd() + rev(),
        }
    }

    /// The label tokens of node `v` ([`Spec::node_labels`]).
    pub(crate) fn labels_of(&self, v: usize) -> Vec<u64> {
        if self.label_row.is_empty() {
            return Vec::new();
        }
        let mut r = [0u64; 2];
        if let Err(e) = self.label_row.read(v as u64, &mut r) {
            self.fail(e);
            return Vec::new();
        }
        let mut out = vec![0u64; (r[1] - r[0]) as usize];
        if let Err(e) = self.label_col.read(r[0], &mut out) {
            self.fail(e);
            return Vec::new();
        }
        out
    }

    /// The element identifier of the edge at forward position `slot`.
    pub(crate) fn edge_id(&self, slot: usize) -> u64 {
        self.ok(self.edge_ids.get(slot as u64), 0)
    }

    /// The type token of the edge at forward position `slot`
    /// ([`Spec::edge_types`]).
    pub(crate) fn edge_type(&self, slot: usize) -> u64 {
        self.ok(self.edge_types.get(slot as u64), 0)
    }

    /// The number of edge property arrays.
    pub(crate) fn edge_props_len(&self) -> usize {
        self.edge_props.len()
    }

    /// Edge property `p` of the edge at forward position `slot`.
    pub(crate) fn edge_prop(&self, p: usize, slot: usize) -> f64 {
        self.ok(self.edge_props[p].get(slot as u64), f64::NAN)
    }

    /// The values of edge property `p` in forward order.
    pub(crate) fn edge_values(&self, p: usize) -> Values<'_> {
        Values {
            cur: self.edge_props[p].cursor(0),
            sticky: &self.sticky,
        }
    }

    /// Node property `p` of node `v`.
    pub(crate) fn node_prop(&self, p: usize, v: usize) -> f64 {
        self.ok(self.node_props[p].get(v as u64), f64::NAN)
    }

    /// Node property `p` of every node, in memory, reserved from `mem`
    /// (node state, design Q5 §5.5).
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`]; the array's read errors.
    pub(crate) fn node_values(&self, p: usize, mem: &mut Mem<'_>) -> Result<Vec<f64>, Error> {
        let mut out = mem.vec(self.n, 0.0)?;
        self.node_props[p].read(0, &mut out)?;
        Ok(out)
    }

    /// Vector property `i` of every node, in memory, reserved from `mem`
    /// (node state, design Q5 §5.5).
    ///
    /// # Errors
    ///
    /// As [`DiskProjection::node_values`].
    pub(crate) fn vectors(&self, i: usize, mem: &mut Mem<'_>) -> Result<Vectors, Error> {
        let dv = &self.vectors[i];
        let mut row64 = mem.vec(dv.row.len() as usize, 0u64)?;
        dv.row.read(0, &mut row64)?;
        let row: Vec<usize> = row64.into_iter().map(|x| x as usize).collect();
        let mut val = mem.vec(dv.val.len() as usize, 0.0)?;
        dv.val.read(0, &mut val)?;
        Ok(Vectors {
            row,
            val,
            scalar: dv.scalar,
        })
    }

    /// The bytes the projection's arrays hold on disk.
    #[cfg(test)]
    pub(crate) fn disk_bytes(&self) -> u64 {
        8 * (self.ids.len()
            + self.fwd_row.len()
            + self.rev_row.len()
            + self.edge_ids.len()
            + self.rev_slot.len())
            + (self.edge_props.len() + self.rev_props.len()) as u64 * self.m as u64 * 8
    }
}

/// A visit map: one flag per node.
#[derive(Debug, Clone)]
pub(crate) struct Visited(Vec<bool>);

impl<I: IndexType> VisitMap<I> for Visited {
    fn visit(&mut self, a: I) -> bool {
        !std::mem::replace(&mut self.0[a.index()], true)
    }

    fn is_visited(&self, a: &I) -> bool {
        self.0[a.index()]
    }

    fn unvisit(&mut self, a: I) -> bool {
        std::mem::replace(&mut self.0[a.index()], false)
    }
}

/// An edge as petgraph sees it; it owns its weight, which petgraph reads
/// by reference.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Edge<I> {
    source: I,
    target: I,
    id: usize,
    weight: f64,
}

impl<I: IndexType> EdgeRef for Edge<I> {
    type NodeId = I;
    type EdgeId = usize;
    type Weight = f64;

    fn source(&self) -> I {
        self.source
    }

    fn target(&self) -> I {
        self.target
    }

    fn weight(&self) -> &f64 {
        &self.weight
    }

    fn id(&self) -> usize {
        self.id
    }
}

impl<I: IndexType> GraphBase for DiskProjection<I> {
    type NodeId = I;
    type EdgeId = usize;
}

impl<I: IndexType> GraphProp for DiskProjection<I> {
    type EdgeType = petgraph::Directed;
}

impl<I: IndexType> Data for DiskProjection<I> {
    type NodeWeight = ();
    type EdgeWeight = f64;
}

impl<I: IndexType> NodeCount for DiskProjection<I> {
    fn node_count(&self) -> usize {
        self.n
    }
}

impl<I: IndexType> EdgeCount for DiskProjection<I> {
    fn edge_count(&self) -> usize {
        self.m
    }
}

impl<I: IndexType> NodeIndexable for DiskProjection<I> {
    fn node_bound(&self) -> usize {
        self.n
    }

    fn to_index(&self, a: I) -> usize {
        a.index()
    }

    fn from_index(&self, i: usize) -> I {
        I::new(i)
    }
}

impl<I: IndexType> NodeCompactIndexable for DiskProjection<I> {}

impl<I: IndexType> EdgeIndexable for DiskProjection<I> {
    fn edge_bound(&self) -> usize {
        self.m
    }

    fn to_index(&self, a: usize) -> usize {
        a
    }

    fn from_index(&self, i: usize) -> usize {
        i
    }
}

impl<I: IndexType> Visitable for DiskProjection<I> {
    type Map = Visited;

    fn visit_map(&self) -> Visited {
        Visited(vec![false; self.n])
    }

    fn reset_map(&self, map: &mut Visited) {
        map.0.clear();
        map.0.resize(self.n, false);
    }
}

/// The neighbours of a node in one direction.
pub(crate) type Neighbors<'a, I> = std::iter::Map<Adj<'a, I>, fn((I, usize)) -> I>;

fn first<I>(e: (I, usize)) -> I {
    e.0
}

impl<'a, I: IndexType> IntoNeighbors for &'a DiskProjection<I> {
    type Neighbors = Neighbors<'a, I>;

    fn neighbors(self, a: I) -> Neighbors<'a, I> {
        self.out(a.index()).map(first as fn((I, usize)) -> I)
    }
}

impl<'a, I: IndexType> IntoNeighborsDirected for &'a DiskProjection<I> {
    type NeighborsDirected = Neighbors<'a, I>;

    fn neighbors_directed(self, a: I, d: Direction) -> Neighbors<'a, I> {
        let adj = match d {
            Direction::Outgoing => self.out(a.index()),
            Direction::Incoming => self.inc(a.index()),
        };
        adj.map(first as fn((I, usize)) -> I)
    }
}

/// The edges of a node in one direction, as petgraph sees them.
#[derive(Debug, Clone)]
pub(crate) struct Edges<'a, I> {
    node: I,
    dir: Direction,
    adj: Adj<'a, I>,
}

impl<I: IndexType> Iterator for Edges<'_, I> {
    type Item = Edge<I>;

    fn next(&mut self) -> Option<Edge<I>> {
        let (other, slot, weight) = self.adj.next_entry()?;
        let (source, target) = match self.dir {
            Direction::Outgoing => (self.node, other),
            Direction::Incoming => (other, self.node),
        };
        Some(Edge {
            source,
            target,
            id: slot,
            weight,
        })
    }
}

impl<'a, I: IndexType> IntoEdges for &'a DiskProjection<I> {
    type Edges = Edges<'a, I>;

    fn edges(self, a: I) -> Edges<'a, I> {
        self.edges_directed(a, Direction::Outgoing)
    }
}

impl<'a, I: IndexType> IntoEdgesDirected for &'a DiskProjection<I> {
    type EdgesDirected = Edges<'a, I>;

    fn edges_directed(self, a: I, dir: Direction) -> Edges<'a, I> {
        Edges {
            node: a,
            dir,
            adj: self.adj(a.index(), dir == Direction::Outgoing, true),
        }
    }
}

/// Every edge of the orientation, node by node.
#[derive(Debug, Clone)]
pub(crate) struct EdgeReferences<'a, I> {
    p: &'a DiskProjection<I>,
    next: usize,
    cur: Option<Edges<'a, I>>,
}

impl<'a, I: IndexType> Iterator for EdgeReferences<'a, I> {
    type Item = Edge<I>;

    fn next(&mut self) -> Option<Edge<I>> {
        loop {
            if let Some(e) = self.cur.as_mut().and_then(Iterator::next) {
                return Some(e);
            }
            if self.next >= self.p.n {
                return None;
            }
            self.cur = Some(self.p.edges(I::new(self.next)));
            self.next += 1;
        }
    }
}

impl<'a, I: IndexType> IntoEdgeReferences for &'a DiskProjection<I> {
    type EdgeRef = Edge<I>;
    type EdgeReferences = EdgeReferences<'a, I>;

    fn edge_references(self) -> EdgeReferences<'a, I> {
        EdgeReferences {
            p: self,
            next: 0,
            cur: None,
        }
    }
}

/// The node indexes `0..n`.
pub(crate) type NodeIdentifiers<I> = std::iter::Map<std::ops::Range<usize>, fn(usize) -> I>;

impl<I: IndexType> IntoNodeIdentifiers for &DiskProjection<I> {
    type NodeIdentifiers = NodeIdentifiers<I>;

    fn node_identifiers(self) -> NodeIdentifiers<I> {
        (0..self.n).map(I::new as fn(usize) -> I)
    }
}

/// A projection written from the arrays of an in-memory one (tests:
/// projections a test builds by hand, and the oracle comparisons).
#[cfg(test)]
pub(crate) fn from_ram<I: IndexType>(
    mem: &mut Mem<'_>,
    r: &ram::Projection<I>,
) -> Result<DiskProjection<I>, Error> {
    fn write<T: Elem>(
        dir: &mut SpillDir,
        xs: impl Iterator<Item = T>,
    ) -> Result<BlockArray<T>, Error> {
        let mut w = ArrayWriter::<T>::new(dir, "ram")?;
        for x in xs {
            w.push(x)?;
        }
        Ok(w.finish()?)
    }
    let mut dir = mem.tx.engine().spill_dir(PROJ_KIND);
    let n = r.ids.len();
    let small = std::mem::size_of::<I>() == 4;
    let cols = |dir: &mut SpillDir, c: &[I]| -> Result<Cols, Error> {
        Ok(if small {
            Cols::Small(write(dir, c.iter().map(|x| x.index() as u32))?)
        } else {
            Cols::Large(write(dir, c.iter().map(|x| x.index() as u64))?)
        })
    };
    let rev_props = r
        .edge_props
        .iter()
        .map(|a| write(&mut dir, r.rev_slot.iter().map(|s| a[*s])))
        .collect::<Result<Vec<_>, _>>()?;
    let parts = Parts {
        n,
        m: r.edge_ids.len(),
        ids: write(&mut dir, r.ids.iter().copied())?,
        fwd_row: write(&mut dir, r.fwd.row.iter().map(|x| *x as u64))?,
        fwd_col: cols(&mut dir, &r.fwd.col)?,
        rev_row: write(&mut dir, r.rev.row.iter().map(|x| *x as u64))?,
        rev_col: cols(&mut dir, &r.rev.col)?,
        edge_ids: write(&mut dir, r.edge_ids.iter().copied())?,
        rev_slot: write(&mut dir, r.rev_slot.iter().map(|x| *x as u64))?,
        edge_props: r
            .edge_props
            .iter()
            .map(|a| write(&mut dir, a.iter().copied()))
            .collect::<Result<Vec<_>, _>>()?,
        rev_props,
        node_props: r
            .node_props
            .iter()
            .map(|a| write(&mut dir, a.iter().copied()))
            .collect::<Result<Vec<_>, _>>()?,
        edge_types: write(&mut dir, r.edge_types.iter().copied())?,
        label_row: write(&mut dir, r.labels.0.iter().map(|x| *x as u64))?,
        label_col: write(&mut dir, r.labels.1.iter().copied())?,
        vectors: r
            .vectors
            .iter()
            .map(|v| {
                Ok::<_, Error>(DiskVectors {
                    row: write(&mut dir, v.row.iter().map(|x| *x as u64))?,
                    val: write(&mut dir, v.val.iter().copied())?,
                    scalar: v.scalar,
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        orientation: r.orientation,
    };
    Ok(parts.into_projection())
}

/// Every array of a disk projection, read back (tests: the equality with
/// the in-memory oracle, design Q7 "Projection").
#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(crate) struct Arrays {
    pub(crate) ids: Vec<u64>,
    pub(crate) fwd_row: Vec<u64>,
    pub(crate) fwd_col: Vec<u64>,
    pub(crate) rev_row: Vec<u64>,
    pub(crate) rev_col: Vec<u64>,
    pub(crate) edge_ids: Vec<u64>,
    pub(crate) rev_slot: Vec<u64>,
    /// Bits, so that NaN equals NaN.
    pub(crate) edge_props: Vec<Vec<u64>>,
    pub(crate) rev_props: Vec<Vec<u64>>,
    pub(crate) node_props: Vec<Vec<u64>>,
    pub(crate) edge_types: Vec<u64>,
    pub(crate) labels: (Vec<u64>, Vec<u64>),
    pub(crate) vectors: Vec<(Vec<u64>, Vec<u64>, bool)>,
    pub(crate) small: bool,
}

#[cfg(test)]
impl Arrays {
    fn all<T: Elem>(a: &BlockArray<T>) -> Vec<T> {
        let mut out = vec![T::default(); a.len() as usize];
        a.read(0, &mut out).expect("a readable array");
        out
    }

    fn bits(a: &BlockArray<f64>) -> Vec<u64> {
        Arrays::all(a).iter().map(|x| x.to_bits()).collect()
    }

    /// The arrays of `p`.
    pub(crate) fn of<I: IndexType>(p: &DiskProjection<I>) -> Arrays {
        Arrays {
            ids: Arrays::all(&p.ids),
            fwd_row: Arrays::all(&p.fwd_row),
            fwd_col: p.fwd_col.all(),
            rev_row: Arrays::all(&p.rev_row),
            rev_col: p.rev_col.all(),
            edge_ids: Arrays::all(&p.edge_ids),
            rev_slot: Arrays::all(&p.rev_slot),
            edge_props: p.edge_props.iter().map(Arrays::bits).collect(),
            rev_props: p.rev_props.iter().map(Arrays::bits).collect(),
            node_props: p.node_props.iter().map(Arrays::bits).collect(),
            edge_types: Arrays::all(&p.edge_types),
            labels: (Arrays::all(&p.label_row), Arrays::all(&p.label_col)),
            vectors: p
                .vectors
                .iter()
                .map(|v| (Arrays::all(&v.row), Arrays::bits(&v.val), v.scalar))
                .collect(),
            small: matches!(p.fwd_col, Cols::Small(_)),
        }
    }

    /// The arrays the in-memory projection `r` holds, in the disk form:
    /// the reverse property arrays are the forward ones through
    /// `rev_slot`.
    pub(crate) fn of_ram<I: IndexType>(r: &ram::Projection<I>) -> Arrays {
        let w = |xs: &[usize]| xs.iter().map(|x| *x as u64).collect::<Vec<_>>();
        let bits = |xs: &[f64]| xs.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        Arrays {
            ids: r.ids.clone(),
            fwd_row: w(&r.fwd.row),
            fwd_col: r.fwd.col.iter().map(|x| x.index() as u64).collect(),
            rev_row: w(&r.rev.row),
            rev_col: r.rev.col.iter().map(|x| x.index() as u64).collect(),
            edge_ids: r.edge_ids.clone(),
            rev_slot: w(&r.rev_slot),
            edge_props: r.edge_props.iter().map(|a| bits(a)).collect(),
            rev_props: r
                .edge_props
                .iter()
                .map(|a| r.rev_slot.iter().map(|s| a[*s].to_bits()).collect())
                .collect(),
            node_props: r.node_props.iter().map(|a| bits(a)).collect(),
            edge_types: r.edge_types.clone(),
            labels: (w(&r.labels.0), r.labels.1.clone()),
            vectors: r
                .vectors
                .iter()
                .map(|v| (w(&v.row), bits(&v.val), v.scalar))
                .collect(),
            small: std::mem::size_of::<I>() == 4,
        }
    }
}

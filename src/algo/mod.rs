//! The graph-algorithm runtime ([TS-25]; rmp #63): one projection, one
//! block scheduler and one procedure binding for every entry of the
//! inventory.
//!
//! * **Entries.** Each algorithm is an [`Entry`] in [`ENTRIES`]: its
//!   procedure names, its keys as `algorithm-entries.md` gives them, its
//!   parallel, randomised and undirected-only flags, the keys that name
//!   the properties it projects, its output columns per mode, and its
//!   function. Registration ([`routines`]), the parameter record
//!   ([`config`]), the projection ([`projection`]), the scheduler
//!   ([`sched`]) and the modes below are shared, so an entry is a key
//!   table and a function from a [`Run`] to an [`Output`].
//! * **Calls.** A `CALL` and [`crate::Session::run_algorithm`] reach
//!   [`invoke`] through the same registry entry (FR-ALG-002). A run reads
//!   the caller's snapshot into a projection on disk ([`projection`]),
//!   computes with its per-node state reserved from the memory cap
//!   ([`mem`]), and removes the projection before it returns its rows. A
//!   read error of the projection fails the run before any row is
//!   returned or written ([`projection::Sticky`]).
//! * **Phases** (rmp #196). A run is two steps: [`project`] parses the
//!   configuration and builds the projections, [`compute`] runs the
//!   entry's function on them and only reads them. [`invoke`] runs the
//!   two, then turns the output into rows or writes it; the bench API
//!   (`crate::bench::algo`, feature `bench`) runs the same two as separate
//!   calls, and may compute again on one projection. Each step is
//!   measured ([`measure`]): its wall-clock time and the most bytes the
//!   transaction held above its holding when the step started (the run's
//!   reservation, the workspaces of its sorts and spools, its workers'
//!   block spools). The figures go to the metrics sink
//!   (`algorithm.projection.*`, `algorithm.compute.*`), to PROFILE's
//!   `ProcedureCall` operator, and to the write modes' `preProcessingMillis`
//!   and `computeMillis`.
//! * **Modes** (FR-ALG-003, FR-ALG-007). Only the stream and write modes
//!   exist, with no graph-name argument; any other mode name is no
//!   registered routine and fails with 42N08. Stream is a `ReadOnly`
//!   routine that returns one row per node. Write is a `ReadWrite` routine
//!   that sets the node property `writeProperty` through the caller's
//!   write set, which the memory cap bounds (FR-LIM-007), checks a closed
//!   graph type like a `SET`, and returns one summary row. Write modes
//!   are counted in the statement's `properties_set`.
//! * **Summary columns.** `nodePropertiesWritten`, `ranIterations`,
//!   `didConverge`, `configuration` (the parameter record), the
//!   `…Millis` times of the run's phases, and `centralityDistribution`:
//!   `min`, `mean`, `max` and the nearest-rank percentiles `p50`, `p75`,
//!   `p90`, `p95`, `p99`, `p999` of the non-NaN values, exact where GDS
//!   reports an HdrHistogram estimate (GDS @ `417d7ecf973d`
//!   `algo-common/.../result/HistogramUtils.java` `centralitySummary`,
//!   studied for the keys only).
//!
//! * **Row outputs** (rmp #64, #69, #94). An entry whose result is not
//!   one float per node returns [`Output::Rows`]: its stream rows, encoded
//!   with the row codec into a [`RowSpool`] as they are produced
//!   ([`Run::emit`]), in memory up to the spool's operator workspace
//!   (Q_op) and then in one spill file of `tmp/` (design Q4 of M-S8Q), so
//!   an output larger than the memory cap does not fail the statement; the
//!   rows are read back in the order they were produced. Its write mode
//!   writes what the rows describe ([`WriteKind`]): node properties,
//!   relationships of type `writeRelationshipType` (PathWrite, RelWrite)
//!   or a flag on edges (EdgePropWrite).
//! * **MAGE entries** take MAGE's positional parameters ([`Arg`]) before
//!   the `configuration` record (TS-25 Names and signatures).
//!
//! [TS-25]: ../../docs/technical-spec/algorithms.md

/// Records an operation of an entry in the test trace ([`trace`]):
/// `trace!(kind, format, args…)`. Under `cfg(test)` only; in normal and
/// release builds it expands to nothing.
#[cfg(test)]
macro_rules! trace {
    ($kind:expr, $($arg:tt)*) => {
        if $crate::algo::trace::on() {
            $crate::algo::trace::push($kind, &format!($($arg)*));
        }
    };
}

/// The release form of the trace macro: nothing.
#[cfg(not(test))]
macro_rules! trace {
    ($($arg:tt)*) => {};
}

mod blossom;
mod centrality;
mod clustering;
mod community;
mod components;
pub(crate) mod config;
mod cycles;
mod derived;
mod flow;
pub(crate) mod functions;
mod kernels;
mod matching;
mod measures;
pub(crate) mod mem;
#[cfg(test)]
pub(crate) mod oracle;
mod pagerank;
mod paths;
pub(crate) mod projection;
pub(crate) mod scale;
pub(crate) mod sched;
mod similarity;
mod structure;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_arguments;
#[cfg(test)]
mod tests_bounds_a;
#[cfg(test)]
mod tests_bounds_b;
#[cfg(test)]
mod tests_centrality;
#[cfg(test)]
mod tests_community;
#[cfg(test)]
mod tests_components;
#[cfg(test)]
mod tests_exit;
#[cfg(test)]
mod tests_flow;
#[cfg(test)]
mod tests_functions;
#[cfg(test)]
mod tests_graphalytics;
#[cfg(test)]
mod tests_limits;
#[cfg(test)]
mod tests_parscan;
#[cfg(test)]
mod tests_paths;
#[cfg(test)]
mod tests_random;
#[cfg(test)]
mod tests_readconc;
#[cfg(test)]
mod tests_structure;
#[cfg(test)]
mod tests_trace_a;
#[cfg(test)]
mod tests_trace_b;
#[cfg(test)]
mod tests_trace_c;
#[cfg(test)]
pub(crate) mod trace;
mod traversal;
mod trees;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::auth::Action;
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::obs::names::algorithms;
use crate::proc::{Body, Parameter, Procs, ReadContext, Routine, Rows, Signature};
use crate::query::exec::write::Written;
use crate::query::exec::{Cx, Held, Workspace};
use crate::storage::spill::{Fixed, OP_KIND, RowSpool};
use crate::types::Value;
use crate::types::limits::Given;
use config::{
    COMMON, Config, Key, NODE_LABELS, NODE_WRITE, ORIENTATION, RELATIONSHIP_TYPES, SEED,
    WRITE_RELATIONSHIP_TYPE,
};
use mem::Mem;
#[cfg(test)]
pub(crate) use paths::haversine_nm;
use projection::{Any, Orientation, Spec, with_projection};
use sched::{Gate, Pace, Sched};

/// The stream columns of a node score (`algorithm-entries.md` Score).
pub(crate) const SCORE: &[&str] = &["nodeId", "score"];

/// The write columns of an iterative ranking (RankWrite).
pub(crate) const RANK_WRITE: &[&str] = &[
    "ranIterations",
    "didConverge",
    "centralityDistribution",
    "preProcessingMillis",
    "computeMillis",
    "postProcessingMillis",
    "writeMillis",
    "nodePropertiesWritten",
    "configuration",
];

/// The stream columns of a path result (`algorithm-entries.md` PathRows).
pub(crate) const PATH_ROWS: &[&str] = &[
    "index",
    "sourceNode",
    "targetNode",
    "totalCost",
    "nodeIds",
    "costs",
    "path",
];

/// The write columns of a path result (PathWrite).
pub(crate) const PATH_WRITE: &[&str] = &[
    "preProcessingMillis",
    "computeMillis",
    "postProcessingMillis",
    "writeMillis",
    "relationshipsWritten",
    "configuration",
];

/// The write columns of a derived node-property write (NodeWrite).
pub(crate) const NODE_WRITE_COLUMNS: &[&str] = &["nodePropertiesWritten", "configuration"];

/// The write columns of a derived relationship write (RelWrite).
pub(crate) const REL_WRITE_COLUMNS: &[&str] = &["relationshipsWritten", "configuration"];

/// The write columns of a derived edge-property write (EdgePropWrite).
pub(crate) const EDGE_PROP_WRITE_COLUMNS: &[&str] =
    &["relationshipPropertiesWritten", "configuration"];

/// A positional parameter of a MAGE entry, before `configuration`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Arg {
    pub(crate) name: &'static str,
    pub(crate) default: ArgDefault,
}

impl Arg {
    pub(crate) const fn new(name: &'static str, default: ArgDefault) -> Arg {
        Arg { name, default }
    }
}

/// The default of a positional parameter.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ArgDefault {
    Required,
    Null,
    Str(&'static str),
    Float(f64),
    Int(i64),
}

/// What a write mode writes, read from the stream rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteKind {
    /// Node property `writeProperty` of the node in column `id` is set to
    /// column `value`.
    NodeProp { id: usize, value: usize },
    /// One relationship of type `writeRelationshipType` from
    /// `sourceNode` to `targetNode` per PathRows row, with `totalCost`,
    /// and `nodeIds` and `costs` when `writeNodeIds` and `writeCosts`
    /// are true. A row whose column `cycle` is true is written only when
    /// `writeNegativeCycles` is true.
    PathRels { cycle: Option<usize> },
    /// One relationship of type `writeRelationshipType` per row, from the
    /// node in column `src` to the node in column `dst`.
    Rels { src: usize, dst: usize },
    /// Edge property `writeProperty` of the edge in column `edge` is set
    /// to true.
    EdgeFlag { edge: usize },
    /// Each field of the record in column `map` is set as the node
    /// property of its name on the node in column `id` (HITS's
    /// `authProperty` and `hubProperty`).
    NodeMap { id: usize, map: usize },
    /// Node property `writeProperty` of the node in column `id` is set to
    /// field `field` of the record in column `map` (SLLPA's
    /// `communityIds`).
    NodeField {
        id: usize,
        map: usize,
        field: &'static str,
    },
    /// One relationship of type `writeRelationshipType` per row, from the
    /// node in column `src` to the node in column `dst`, with property
    /// `writeProperty` set to column `value` (node similarity, KNN).
    RelsProp {
        src: usize,
        dst: usize,
        value: usize,
    },
    /// Node property `writeProperty` of each node in the list in column
    /// `ids` is set to column `value` (the condensation's `componentId`).
    NodeList { ids: usize, value: usize },
    /// As `NodeProp` with column `value`, or column `levels` when
    /// `includeIntermediateCommunities` is true: Louvain and Leiden write
    /// the list of intermediate communities then (GDS
    /// `LouvainWriteStep.java:68-72`, `LeidenWriteStep.java:71-75`).
    Levels {
        id: usize,
        levels: usize,
        value: usize,
    },
}

/// An algorithm of the inventory (module documentation).
pub(crate) struct Entry {
    /// The inventory numbers the entry serves (ALG-043 is ALG-042 with
    /// `sourceNodes`).
    pub(crate) algs: &'static [u16],
    /// The stream procedure's name.
    pub(crate) stream: &'static str,
    /// The write procedure's name, if the entry has a write mode.
    pub(crate) write: Option<&'static str>,
    /// The entry's keys, after the common keys.
    pub(crate) keys: &'static [Key],
    /// Runs on up to `concurrency` workers (`algorithm-entries.md`
    /// Parallel classification).
    pub(crate) parallel: bool,
    /// Takes `randomSeed`.
    pub(crate) randomised: bool,
    /// Defined only for undirected graphs: always runs `UNDIRECTED`.
    pub(crate) undirected: bool,
    /// Keys whose string value names an edge property to project.
    pub(crate) edge_props: &'static [&'static str],
    /// Keys whose string value names a node property to project.
    pub(crate) node_props: &'static [&'static str],
    /// Keys whose value names node properties to project as vectors (a
    /// string, a list of strings or a [`config::Ty::Props`] record).
    pub(crate) vector_props: &'static [&'static str],
    pub(crate) stream_columns: &'static [&'static str],
    pub(crate) write_columns: &'static [&'static str],
    /// The computation.
    pub(crate) run: fn(&mut Run<'_, '_>) -> Result<Output, Error>,
    /// MAGE's positional parameters, before `configuration`.
    pub(crate) args: &'static [Arg],
    /// The positional parameters whose string value names an edge
    /// property to project, after those of `edge_props`.
    pub(crate) edge_args: &'static [usize],
    /// Node properties projected by name, after those of `node_props`.
    pub(crate) named_node_props: &'static [&'static str],
    /// Projects each edge's type and each node's labels.
    pub(crate) edge_types: bool,
    pub(crate) node_labels: bool,
    /// Projects a second graph from `otherNodeLabels` and
    /// `otherRelationshipTypes` ([`Run::other`]).
    pub(crate) second: bool,
    /// The keys of the write mode.
    pub(crate) write_keys: &'static [Key],
    pub(crate) write_kind: WriteKind,
}

impl Entry {
    /// The fields an entry leaves at their usual value.
    pub(crate) const BASE: Entry = Entry {
        algs: &[],
        stream: "",
        write: None,
        keys: &[],
        parallel: false,
        randomised: false,
        undirected: false,
        edge_props: &[],
        node_props: &[],
        vector_props: &[],
        stream_columns: &[],
        write_columns: &[],
        run: no_run,
        args: &[],
        edge_args: &[],
        named_node_props: &[],
        edge_types: false,
        node_labels: false,
        second: false,
        write_keys: NODE_WRITE,
        write_kind: WriteKind::NodeProp { id: 0, value: 1 },
    };
}

/// The function of [`Entry::BASE`], replaced by every entry.
fn no_run(_: &mut Run<'_, '_>) -> Result<Output, Error> {
    Err(Error::new(
        codes::C50N00,
        "internal error: an entry without a function",
    ))
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (ALG-{:03?})", self.stream, self.algs)
    }
}

/// Every entry.
pub(crate) static ENTRIES: &[Entry] = &[
    pagerank::ENTRY,
    traversal::BFS,
    traversal::DFS,
    traversal::AT_HOP,
    traversal::BY_HOP,
    traversal::PATH_EXPAND,
    traversal::PATH_SUBGRAPH_NODES,
    traversal::PATH_SUBGRAPH_ALL,
    traversal::RANDOM_WALK,
    traversal::TOPOLOGICAL_SORT,
    traversal::ANCESTORS,
    traversal::DESCENDANTS,
    traversal::HAS_PATH,
    traversal::DOMINATORS,
    paths::UNWEIGHTED,
    paths::DIJKSTRA,
    paths::DIJKSTRA_ALL,
    paths::BIDIRECTIONAL,
    paths::ASTAR,
    paths::BELLMAN_FORD,
    paths::NEGATIVE_CYCLE,
    paths::SPFA,
    paths::DELTA,
    paths::JOHNSON,
    paths::FLOYD_WARSHALL,
    paths::SEIDEL,
    paths::ALL_PAIRS,
    paths::ALL_SHORTEST_BETWEEN,
    paths::YENS,
    paths::K_SHORTEST,
    paths::ALL_SIMPLE_PATHS,
    paths::LONGEST_PATH,
    cycles::CYCLES,
    cycles::CIRCUITS,
    cycles::TSP,
    cycles::VRP,
    structure::IS_ISOMORPHIC,
    structure::IS_ISOMORPHIC_SUBGRAPH,
    structure::BIPARTITE,
    structure::TOURNAMENT,
    structure::GRAPHLIKE,
    structure::CLOSURE,
    structure::REDUCTION,
    centrality::DEGREE,
    centrality::BETWEENNESS,
    centrality::CLOSENESS,
    centrality::HARMONIC,
    pagerank::EIGENVECTOR,
    centrality::KATZ,
    pagerank::ARTICLE_RANK,
    centrality::HITS,
    centrality::CELF,
    similarity::NODE_SIMILARITY,
    similarity::NODE_SIMILARITY_FILTERED,
    similarity::KNN,
    similarity::KNN_FILTERED,
    community::LOUVAIN,
    community::LEIDEN,
    community::LABEL_PROPAGATION,
    community::SLLPA,
    community::MODULARITY_OPTIMIZATION,
    community::MAX_K_CUT,
    community::MODULARITY,
    community::CONDUCTANCE,
    clustering::SPECTRAL,
    clustering::BALANCED_CUT,
    clustering::KMEANS,
    clustering::HDBSCAN,
    components::WCC,
    components::CONNECTED,
    components::SCC,
    components::CONDENSATION,
    components::BICONNECTED,
    components::ARTICULATION_POINTS,
    components::BRIDGES,
    components::KCORE,
    measures::TRIANGLE_COUNT,
    measures::TRIANGLES,
    measures::LOCAL_CLUSTERING,
    measures::ECCENTRICITY,
    measures::GIRTH,
    measures::LAPLACIAN,
    trees::SPANNING_TREE,
    trees::K_SPANNING_TREE,
    trees::COUNT_SPANNING_TREES,
    trees::STEINER_TREE,
    trees::PRIZE_STEINER_TREE,
    flow::MAX_FLOW,
    flow::MIN_COST_FLOW,
    matching::MAXIMUM_MATCHING,
    matching::BIPARTITE_MATCHING,
    matching::MAXIMAL_CLIQUES,
    matching::CLIQUE_COUNTING,
    matching::GREEDY_COLORING,
    matching::DSATUR,
    matching::K1_COLORING,
    matching::FEEDBACK_ARC_SET,
    matching::SET_COVER,
];

/// The mode of an algorithm routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AlgoMode {
    Stream,
    Write,
}

/// What an entry's function runs with.
pub(crate) struct Run<'r, 'm> {
    /// The mode of the call: a write mode may write rows the stream mode
    /// does not return (every node's flag of ALG-090, no root row for a
    /// tree's relationships).
    pub(crate) mode: AlgoMode,
    pub(crate) graph: &'r Any,
    pub(crate) cfg: &'r Config,
    pub(crate) sched: &'r Sched,
    pub(crate) mem: &'r mut Mem<'m>,
    /// The positional arguments ([`Entry::args`]).
    pub(crate) args: &'r [Value],
    /// The second projection ([`Entry::second`]).
    pub(crate) other: Option<&'r Any>,
}

impl Run<'_, '_> {
    /// Appends `row` to `rows` (module documentation).
    ///
    /// # Errors
    ///
    /// As [`OutRows::push`].
    pub(crate) fn emit(&mut self, rows: &mut OutRows, row: Vec<Value>) -> Result<(), Error> {
        rows.push(self.mem, &row)
    }

    /// The token of name `name` of `kind`, `None` if no element has it.
    pub(crate) fn token(&self, kind: TokenKind, name: &str) -> Option<u64> {
        self.mem.tx.engine().token_id(kind, name)
    }
}

/// The rows of an entry, spooled (module documentation): a [`RowSpool`]
/// of `op-<n>` files, encoded with the row codec, whose memory is an
/// operator workspace while the run pushes them and a [`Fixed`]
/// reservation for the buffer that reads them back.
#[derive(Default)]
pub(crate) struct OutRows {
    /// Boxed: a spool is large, and [`Output`] holds an `OutRows`.
    spool: Option<Box<RowSpool>>,
    ws: Workspace,
    len: usize,
    buf: Vec<u8>,
    /// The memory of the read buffer, once reading starts.
    read: Option<Fixed>,
}

impl std::fmt::Debug for OutRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutRows")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl PartialEq for OutRows {
    /// Spools are compared by length only (tests compare decoded rows).
    fn eq(&self, other: &OutRows) -> bool {
        self.len == other.len
    }
}

impl OutRows {
    /// An empty spool; its file is created at the first spill.
    pub(crate) fn new() -> OutRows {
        OutRows::default()
    }

    /// The number of rows.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Reserves `bytes` for the encoding buffer and grows it to that
    /// capacity, so that the encoding of a row of up to `bytes` bytes does
    /// not reallocate it (a row whose size grows with the graph, rmp #173).
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    pub(crate) fn reserve_row(&mut self, mem: &mut Mem<'_>, bytes: usize) -> Result<(), Error> {
        mem.grow(bytes)?;
        self.buf.reserve_exact(bytes);
        Ok(())
    }

    /// Appends `row`.
    ///
    /// # Errors
    ///
    /// 22N11-free storage errors of the spool (ENOSPC included); 51N72 or
    /// 51N73 when the memory refuses the spool's minimum.
    pub(crate) fn push(&mut self, mem: &mut Mem<'_>, row: &[Value]) -> Result<(), Error> {
        self.buf.clear();
        crate::types::record::encode_row(row, &mut self.buf)
            .map_err(|_| crate::query::expr::internal("an algorithm row too large to spool"))?;
        let buf = std::mem::take(&mut self.buf);
        let r = self.push_record(mem, &buf);
        self.buf = buf;
        r
    }

    /// Appends one encoded row.
    fn push_record(&mut self, mem: &mut Mem<'_>, rec: &[u8]) -> Result<(), Error> {
        let spool = match &mut self.spool {
            Some(s) => s,
            None => self
                .spool
                .insert(Box::new(RowSpool::new(mem.tx.engine().spill_dir(OP_KIND)))),
        };
        // An entry may return a row per node, edge or node pair (rmp #417).
        mem.st.tick()?;
        let mut b = mem.budget(&mut self.ws);
        spool.push(rec, &mut b)?;
        self.len += 1;
        Ok(())
    }

    /// Appends the rows of `other`, a block's spool of
    /// [`Sched::map_spooled`], in order.
    ///
    /// # Errors
    ///
    /// As [`OutRows::push`].
    pub(crate) fn append(
        &mut self,
        mem: &mut Mem<'_>,
        mut other: sched::BlockRows,
    ) -> Result<(), Error> {
        while let Some(rec) = other.spool.next(&mut other.budget)? {
            self.push_record(mem, rec)?;
        }
        Ok(())
    }

    /// The next row, `None` after the last; the first call ends the
    /// pushes. `pool` gives the read buffer's memory.
    ///
    /// # Errors
    ///
    /// The spool's read errors; 51N72 when the cap refuses the read
    /// buffer.
    pub(crate) fn next_row(
        &mut self,
        pool: &crate::storage::pool::Pool,
    ) -> Result<Option<Vec<Value>>, Error> {
        let Some(spool) = &mut self.spool else {
            return Ok(None);
        };
        let b = match &mut self.read {
            Some(b) => b,
            None => self.read.insert(Fixed::reserve(pool, 0)?),
        };
        match spool.next(b)? {
            None => Ok(None),
            Some(rec) => crate::types::record::decode_row(rec)
                .map(Some)
                .ok_or_else(|| crate::query::expr::internal("a malformed spooled algorithm row")),
        }
    }

    /// Every row, read back (tests and the stream-output oracle).
    #[cfg(test)]
    pub(crate) fn rows(mut self, pool: &crate::storage::pool::Pool) -> Vec<Vec<Value>> {
        let mut out = Vec::new();
        while let Some(r) = self.next_row(pool).expect("a readable spool") {
            out.push(r);
        }
        out
    }
}

/// What an entry computes.
#[derive(Debug, PartialEq)]
pub(crate) enum Output {
    /// One float per projected node, by dense index; an iterative entry
    /// adds its iteration count and whether it converged.
    NodeFloats {
        values: Vec<f64>,
        ran_iterations: Option<u64>,
        did_converge: Option<bool>,
    },
    /// The stream rows, and the values of the write mode's columns that
    /// the rows do not give (`containsNegativeCycle`, `bipartite`).
    Rows {
        rows: OutRows,
        extra: Vec<(&'static str, Value)>,
    },
}

/// The routines of every entry, for the registry.
pub(crate) fn routines() -> Vec<Routine> {
    let params = |e: &Entry| {
        let mut ps: Vec<Parameter> = e
            .args
            .iter()
            .map(|a| match a.default {
                ArgDefault::Required => Parameter::new(a.name),
                ArgDefault::Null => Parameter::with_default(a.name, Value::Null),
                ArgDefault::Str(s) => Parameter::with_default(a.name, Value::string(s)),
                ArgDefault::Float(f) => Parameter::with_default(a.name, Value::Float(f)),
                ArgDefault::Int(i) => Parameter::with_default(a.name, Value::Int(i)),
            })
            .collect();
        ps.push(Parameter::with_default(
            "configuration",
            Value::Record(Vec::new().into()),
        ));
        ps
    };
    let mut out = Vec::new();
    for e in ENTRIES {
        // An entry with no stream mode (ALG-149) has no stream name.
        if !e.stream.is_empty() {
            out.push(Routine {
                sig: Signature::new(e.stream, params(e), e.stream_columns),
                body: Body::Algo(e, AlgoMode::Stream),
            });
        }
        if let Some(w) = e.write {
            out.push(Routine {
                sig: Signature::new(w, params(e), e.write_columns),
                body: Body::Algo(e, AlgoMode::Write),
            });
        }
    }
    out.extend(functions::routines());
    out
}

/// The GQL statement and parameters with which the Rust API calls the
/// algorithm routine `name` (TS-25 Rust API): `CALL name($p0, …)`, each
/// argument the value `parameters` gives under the signature's parameter
/// name, or that parameter's default when a later one is given. The
/// statement runs through the same binder and registry entry as a `CALL`
/// (FR-ALG-002); a missing required parameter fails there.
///
/// # Errors
///
/// 42N08 if no algorithm routine is named `name`; 22N11 for a key of
/// `parameters` that is no parameter of the routine.
pub(crate) fn call(
    procs: &Procs,
    name: &str,
    mut parameters: Given,
) -> Result<(String, Given), Error> {
    let no_such = || Error::new(codes::C42N08, format!("no such procedure: {name}"));
    let routine = procs.get(name).ok_or_else(no_such)?;
    let r = routine.get();
    if !matches!(r.body, Body::Algo(..) | Body::Gds(_)) {
        return Err(no_such());
    }
    if parameters
        .keys()
        .any(|k| !r.sig.params.iter().any(|p| p.name == *k))
    {
        let names: Vec<&str> = r.sig.params.iter().map(|p| p.name.as_str()).collect();
        return Err(Error::new(
            codes::C22N11,
            format!(
                "invalid argument: unknown parameter of the procedure {name}, which takes {}",
                names.join(", ")
            ),
        ));
    }
    let given = r
        .sig
        .params
        .iter()
        .rposition(|p| parameters.contains_key(&p.name))
        .map_or(0, |i| i + 1);
    let mut args = Given(crate::Parameters::new());
    let mut list = Vec::with_capacity(given);
    for (i, p) in r.sig.params[..given].iter().enumerate() {
        let v = parameters
            .0
            .remove(&p.name)
            .or_else(|| p.default.clone())
            .unwrap_or(Value::Null);
        args.0.insert(format!("p{i}"), v);
        list.push(format!("$p{i}"));
    }
    let quoted: Vec<String> = name
        .split('.')
        .map(|part| format!("`{}`", part.replace('`', "``")))
        .collect();
    Ok((
        format!("CALL {}({})", quoted.join("."), list.join(", ")),
        args,
    ))
}

/// The actions a run performs (TS-23): it traverses and reads the
/// working graph, and a write mode sets properties in it, and creates
/// relationships when it writes them.
pub(crate) fn requests(e: &Entry, mode: AlgoMode) -> Vec<(Action, bool)> {
    let mut r = vec![(Action::Traverse, false), (Action::Read, false)];
    if mode == AlgoMode::Write {
        if matches!(
            e.write_kind,
            WriteKind::PathRels { .. } | WriteKind::Rels { .. } | WriteKind::RelsProp { .. }
        ) {
            r.push((Action::Create, false));
        }
        r.push((Action::SetProperty, false));
    }
    r
}

/// The keys of `e` in `mode`: the common keys, `randomSeed`, the entry's,
/// then `writeProperty`.
pub(crate) fn keys(e: &Entry, mode: AlgoMode) -> Vec<Key> {
    let mut k = COMMON.to_vec();
    if e.randomised {
        k.push(SEED);
    }
    k.extend_from_slice(e.keys);
    if mode == AlgoMode::Write {
        k.extend_from_slice(e.write_keys);
    }
    k
}

/// The node properties key `key` names: a string, a list of strings, or
/// the names of a [`config::Ty::Props`] record.
fn vector_names(cfg: &Config, key: &str) -> Vec<String> {
    match cfg.get(key) {
        Value::String(s) => vec![s.to_string()],
        Value::List(_) => cfg.names(key).into_iter().map(str::to_string).collect(),
        Value::Record(_) => cfg.props(key).into_iter().map(|(n, _)| n).collect(),
        _ => Vec::new(),
    }
}

/// Refuses a name that no element of the database ever had, as GDS's
/// projection does: a misspelt label, edge type or property would
/// otherwise select nothing, or read as NaN, without notice (rmp #480).
///
/// # Errors
///
/// 22N11 for an unknown name, without the name: no error shows what a
/// configuration holds (FR-OBS-002).
fn known<'a>(
    mem: &Mem<'_>,
    kind: TokenKind,
    names: impl Iterator<Item = &'a String>,
) -> Result<(), Error> {
    let what = match kind {
        TokenKind::Label => "label",
        TokenKind::EdgeType => "edge type",
        _ => "property",
    };
    for name in names {
        if mem.tx.engine().token_id(kind, name).is_none() {
            return Err(Error::new(
                codes::C22N11,
                format!(
                    "invalid argument: the configuration names a {what} that the database does not hold"
                ),
            ));
        }
    }
    Ok(())
}

/// `None` for `["*"]`, else the names.
fn filter(cfg: &Config, key: &str) -> Option<Vec<String>> {
    let names = cfg.names(key);
    (!names.contains(&"*")).then(|| names.into_iter().map(str::to_string).collect())
}

/// Elapsed milliseconds since `t`.
fn millis(t: Instant) -> Value {
    millis_of(t.elapsed())
}

/// `d` in whole milliseconds.
fn millis_of(d: Duration) -> Value {
    Value::Int(i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The figures of one phase of a run (module documentation, Phases).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Phase {
    /// The wall-clock time of the phase.
    pub elapsed: Duration,
    /// The most bytes the transaction held above what it held when the
    /// phase started: the run's own reservation, the workspaces of its
    /// sorts and spools and the block spools of its workers.
    pub peak_bytes: u64,
}

/// The first step of a run (module documentation, Phases): an entry's
/// mode, parsed parameters and built projections.
pub(crate) struct Projected {
    pub(crate) entry: &'static Entry,
    pub(crate) mode: AlgoMode,
    pub(crate) cfg: Config,
    /// The positional arguments ([`Entry::args`]).
    pub(crate) positional: Vec<Value>,
    pub(crate) graph: Any,
    /// The second projection ([`Entry::second`]).
    pub(crate) other: Option<Any>,
    /// The figures of the projection phase.
    pub(crate) phase: Phase,
}

/// The phase a [`measure`] call measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhaseKind {
    Projection,
    Compute,
}

/// Runs phase `kind` of a run as `f` and returns its figures (module
/// documentation, Phases). The statement's `peak_memory` is set to what
/// the transaction holds when the phase starts, so every reservation of
/// the phase raises it from there, and is restored to the larger of its
/// old value and the phase's peak afterwards, whether `f` fails or not.
/// A phase that succeeds is sent to the metrics sink, and added to the
/// statement's PROFILE figures when the statement is profiled.
///
/// # Errors
///
/// The errors of `f`.
fn measure<'r, T>(
    mem: &mut Mem<'r>,
    kind: PhaseKind,
    f: impl FnOnce(&mut Mem<'r>) -> Result<T, Error>,
) -> Result<(T, Phase), Error> {
    let started = Instant::now();
    let base = mem.tx.memory_held();
    let before = std::mem::replace(&mut mem.st.peak_memory, base);
    let out = f(mem);
    let elapsed = started.elapsed();
    let peak = mem.st.peak_memory;
    mem.st.peak_memory = before.max(peak);
    let out = out?;
    let phase = Phase {
        elapsed,
        peak_bytes: peak.saturating_sub(base),
    };
    let ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    let (time, bytes) = match kind {
        PhaseKind::Projection => (
            algorithms::PROJECTION_DURATION,
            algorithms::PROJECTION_PEAK_BYTES,
        ),
        PhaseKind::Compute => (algorithms::COMPUTE_DURATION, algorithms::COMPUTE_PEAK_BYTES),
    };
    let sink = &mem.tx.engine().core().sink;
    sink.histogram(time, ns);
    sink.histogram(bytes, phase.peak_bytes);
    if mem.st.profile.is_some() {
        let p = &mut mem.st.algo_phases;
        match kind {
            PhaseKind::Projection => {
                p.projection_ns += ns;
                p.projection_peak_memory = p.projection_peak_memory.max(phase.peak_bytes);
            }
            PhaseKind::Compute => {
                p.compute_ns += ns;
                p.compute_peak_memory = p.compute_peak_memory.max(phase.peak_bytes);
            }
        }
    }
    Ok((out, phase))
}

/// The first step of a run of entry `e` in `mode` with `args` (module
/// documentation, Phases): parses the configuration and builds the
/// projections of graph `g`, measured as the projection phase.
///
/// # Errors
///
/// 22N11 and 22G03 for the configuration; 51N72 and 51N73 when the memory
/// refuses; 25N14 once the statement is stopped; storage errors.
pub(crate) fn project(
    e: &'static Entry,
    mode: AlgoMode,
    mem: &mut Mem<'_>,
    g: &crate::storage::graph::Graph,
    args: &[Value],
) -> Result<Projected, Error> {
    let ((cfg, graph, other), phase) = measure(mem, PhaseKind::Projection, |mem| {
        #[cfg(test)]
        oracle::note_graph(mem, g);
        let positional = &args[..e.args.len()];
        let mut cfg = Config::parse(&args[e.args.len()], &keys(e, mode))?;
        // ALG-121 with `semantics: 'GRAPHALYTICS'` is defined on directed
        // graphs too (rmp #147).
        if e.undirected && !cfg.graphalytics() {
            cfg.set(ORIENTATION, Value::string("UNDIRECTED"));
        }
        let mut node_props: Vec<String> = e
            .node_props
            .iter()
            .filter_map(|k| cfg.str(k).map(str::to_string))
            .collect();
        node_props.extend(e.named_node_props.iter().map(|p| (*p).to_string()));
        let spec = Spec {
            labels: filter(&cfg, NODE_LABELS),
            types: filter(&cfg, RELATIONSHIP_TYPES),
            edge_props: e
                .edge_props
                .iter()
                .filter_map(|k| cfg.str(k).map(str::to_string))
                .chain(e.edge_args.iter().filter_map(|i| match &positional[*i] {
                    Value::String(s) => Some(s.to_string()),
                    _ => None,
                }))
                .collect(),
            node_props,
            edge_types: e.edge_types,
            node_labels: e.node_labels,
            vector_props: e
                .vector_props
                .iter()
                .flat_map(|k| vector_names(&cfg, k))
                .collect(),
        };
        let named = e.named_node_props;
        known(mem, TokenKind::Label, spec.labels.iter().flatten())?;
        known(mem, TokenKind::EdgeType, spec.types.iter().flatten())?;
        known(
            mem,
            TokenKind::PropertyKey,
            spec.edge_props
                .iter()
                // The name an entry takes by default is no misspelling.
                .filter(|p| {
                    let own = |a: &Arg| matches!(a.default, ArgDefault::Str(d) if d == p.as_str());
                    !e.edge_args.iter().any(|i| own(&e.args[*i]))
                })
                .chain(&spec.vector_props)
                .chain(
                    spec.node_props
                        .iter()
                        .filter(|p| !named.contains(&p.as_str())),
                ),
        )?;
        let orientation = Orientation::of(cfg.str(ORIENTATION));
        // FR-ALG-008: the build's workers are `readConcurrency`'s, not
        // `concurrency`'s, which bounds the computation only.
        let read_concurrency = cfg.read_concurrency();
        let graph = projection::build(mem, g, &spec, orientation, read_concurrency)?;
        let other = if e.second {
            let other = Spec {
                labels: filter(&cfg, "otherNodeLabels"),
                types: filter(&cfg, "otherRelationshipTypes"),
                ..Spec::default()
            };
            known(mem, TokenKind::Label, other.labels.iter().flatten())?;
            known(mem, TokenKind::EdgeType, other.types.iter().flatten())?;
            Some(projection::build(
                mem,
                g,
                &other,
                orientation,
                read_concurrency,
            )?)
        } else {
            None
        };
        Ok((cfg, graph, other))
    })?;
    Ok(Projected {
        entry: e,
        mode,
        cfg,
        positional: args[..e.args.len()].to_vec(),
        graph,
        other,
        phase,
    })
}

/// The second step of a run (module documentation, Phases): runs the
/// entry of `p` on its projections, measured as the compute phase. The
/// projections are only read, so the step may run again on the same `p`.
///
/// # Errors
///
/// 51N72 and 51N73 when the memory refuses; 25N14 once the statement is
/// stopped; a read error of a projection; the entry's errors.
pub(crate) fn compute(p: &Projected, mem: &mut Mem<'_>) -> Result<(Output, Phase), Error> {
    measure(mem, PhaseKind::Compute, |mem| {
        let (e, graph, other) = (p.entry, &p.graph, p.other.as_ref());
        let n = with_projection!(graph, g => g.node_count());
        // Every block's status check also fails with a projection's read
        // error (module documentation).
        let stickies: Vec<Arc<projection::Sticky>> = std::iter::once(graph.sticky())
            .chain(other.map(Any::sticky))
            .collect();
        let statement = mem.check();
        let check: crate::query::exec::Check = crate::sync::Arc::new(move |i| {
            for s in &stickies {
                s.check()?;
            }
            statement.as_ref().map_or(Ok(()), |c| c(i))
        });
        #[allow(unused_mut, reason = "the probe key is set under test only")]
        let mut sched = Sched::new(n, p.cfg.concurrency(), e.parallel, Some(check));
        #[cfg(test)]
        {
            sched.probe = Some(mem.tx.engine().core().location.display().to_string());
        }
        #[cfg(test)]
        let accounting = mem_check::Window::start(mem);
        #[allow(unused_mut, reason = "the measured closure assigns it under test")]
        let mut run = || {
            (e.run)(&mut Run {
                mode: p.mode,
                graph,
                cfg: &p.cfg,
                sched: &sched,
                mem: &mut *mem,
                args: &p.positional,
                other,
            })
        };
        #[cfg(not(test))]
        let out = run();
        #[cfg(test)]
        let out = {
            let mut out = None;
            let info = allocation_counter::measure(|| out = Some(run()));
            let m = with_projection!(graph, g => g.edge_count());
            accounting.finish(mem, e, n, m, info.bytes_max);
            out.expect("the run ran")
        };
        // A read error of a projection fails the run, whatever the entry
        // returned (module documentation).
        let out = out.and_then(|o| {
            graph.sticky().check()?;
            if let Some(other) = other {
                other.sticky().check()?;
            }
            Ok(o)
        });
        #[cfg(test)]
        let out = oracle_check(e, p.mode, mem, graph, other, &p.cfg, &p.positional, out);
        out
    })
}

/// Runs entry `e` in `mode` with `args` (module documentation): the
/// projection step, then the compute step, then the rows.
///
/// # Errors
///
/// As [`project`] and [`compute`]; the write-back's errors.
pub(crate) fn invoke(
    e: &'static Entry,
    mode: AlgoMode,
    cx: &mut ReadContext<'_>,
    args: &[Value],
) -> Result<Rows, Error> {
    let g = cx.st.graphs[cx.graph];
    let mut mem = Mem::new(cx.tx, cx.st);
    let (p, (out, computed)) = mem.or_on_disk(|mem| {
        let p = project(e, mode, mem, &g, args)?;
        let r = compute(&p, mem)?;
        Ok((p, r))
    })?;
    let Projected {
        cfg,
        graph,
        other,
        phase,
        ..
    } = p;
    let times = (millis_of(phase.elapsed), millis_of(computed.elapsed));
    drop(other);
    match out {
        Output::NodeFloats {
            values,
            ran_iterations,
            did_converge,
        } => {
            let ids = with_projection!(&graph, p => p.ids_vec(&mut mem))?;
            drop(graph);
            let held = mem.finish(ids.len() * (size_of::<u64>() + size_of::<f64>()))?;
            node_floats(
                e,
                mode,
                cx,
                held,
                &g,
                &cfg,
                ids,
                values,
                (ran_iterations, did_converge),
                times,
            )
        }
        Output::Rows { rows, extra } => {
            drop(graph);
            mem.keep(0);
            spooled_rows(e, mode, cx, &g, &cfg, rows, &extra, times)
        }
    }
}

/// The rows of an entry whose output is [`Output::Rows`]: the spooled rows
/// in stream mode; in write mode, the write-back of the rows and its
/// summary row. `times` are the projection and compute phases' times.
///
/// # Errors
///
/// The spool's read errors; the write-back's errors.
#[allow(
    clippy::too_many_arguments,
    reason = "the parts of one run, handed over once"
)]
fn spooled_rows(
    e: &Entry,
    mode: AlgoMode,
    cx: &mut ReadContext<'_>,
    g: &crate::storage::graph::Graph,
    cfg: &Config,
    mut rows: OutRows,
    extra: &[(&'static str, Value)],
    (pre, compute): (Value, Value),
) -> Result<Rows, Error> {
    let pool = cx.tx.engine().core_arc();
    match mode {
        AlgoMode::Stream => {
            // Weak: a stream held past `close` must not keep the database's
            // files open.
            let core = crate::sync::Arc::downgrade(&pool);
            Ok(Box::new(std::iter::from_fn(move || match core.upgrade() {
                Some(core) => rows.next_row(&core.pool).transpose(),
                None => Some(Err(crate::api::closed_error())),
            })))
        }
        AlgoMode::Write => {
            let writing = Instant::now();
            let mut failed = None;
            let written = {
                let mut it = std::iter::from_fn(|| match rows.next_row(&pool.pool) {
                    Ok(r) => r,
                    Err(e) => {
                        failed = Some(e);
                        None
                    }
                });
                write_back(|| write_rows(cx, g, cfg, e.write_kind, &mut it))?
            };
            if let Some(e) = failed {
                return Err(e);
            }
            let summary = Summary {
                written: written.0,
                rels_written: written.1,
                edge_props_written: written.2,
                ran_iterations: None,
                did_converge: None,
                distribution: Value::Null,
                pre,
                compute,
                write: millis(writing),
                config: cfg.record(),
                extra,
            };
            let row = e
                .write_columns
                .iter()
                .map(|c| summary.column(c))
                .collect::<Vec<_>>();
            Ok(Box::new(std::iter::once(Ok(row))))
        }
    }
}

/// The bench API's rows of a computed run (`crate::bench`): those
/// [`invoke`] returns for the same output, with the projections kept for
/// the next compute step, and the run's reservation shrunk back to what
/// the projection step left, `level` bytes.
///
/// # Errors
///
/// As [`invoke`].
#[cfg(feature = "bench")]
pub(crate) fn bench_rows(
    p: &Projected,
    cx: &mut ReadContext<'_>,
    held: Held,
    level: u64,
    out: Output,
    computed: Phase,
) -> Result<(Rows, Held), Error> {
    let g = cx.st.graphs[cx.graph];
    let times = (millis_of(p.phase.elapsed), millis_of(computed.elapsed));
    let mut mem = Mem::resume(cx.tx, cx.st, held, mem::Share::default());
    match out {
        Output::NodeFloats {
            values,
            ran_iterations,
            did_converge,
        } => {
            let ids = with_projection!(&p.graph, q => q.ids_vec(&mut mem))?;
            let rows_held = mem.split(ids.len() * (size_of::<u64>() + size_of::<f64>()))?;
            let kept = mem.keep(usize::try_from(level).unwrap_or(usize::MAX));
            let rows = node_floats(
                p.entry,
                p.mode,
                cx,
                rows_held,
                &g,
                &p.cfg,
                ids,
                values,
                (ran_iterations, did_converge),
                times,
            )?;
            Ok((rows, kept))
        }
        Output::Rows { rows, extra } => {
            let kept = mem.keep(usize::try_from(level).unwrap_or(usize::MAX));
            let rows = spooled_rows(p.entry, p.mode, cx, &g, &p.cfg, rows, &extra, times)?;
            Ok((rows, kept))
        }
    }
}

/// Checks a stream run's outcome against the stream-output oracle
/// ([`oracle`]) and returns it with its rows re-spooled.
#[cfg(test)]
#[allow(clippy::too_many_arguments, reason = "the parts of one run")]
fn oracle_check(
    e: &Entry,
    mode: AlgoMode,
    mem: &mut Mem<'_>,
    graph: &Any,
    other: Option<&Any>,
    cfg: &Config,
    positional: &[Value],
    out: Result<Output, Error>,
) -> Result<Output, Error> {
    if mode != AlgoMode::Stream {
        return out;
    }
    let fp = with_projection!(graph, p => p.fingerprint())
        ^ other.map_or(0, |o| {
            with_projection!(o, p => p.fingerprint()).rotate_left(1)
        });
    let shown = oracle::shown(cfg);
    let key = oracle::key(e.stream, &shown, positional, fp);
    let pool = mem.tx.engine().core_arc();
    match out {
        Ok(Output::Rows { rows, extra }) => {
            let all = rows.rows(&pool.pool);
            oracle::dump(e.stream, key, &shown, positional, Ok(&all));
            oracle::check(e.stream, key, Ok(&all));
            let mut again = OutRows::new();
            for r in &all {
                again.push(mem, r)?;
            }
            Ok(Output::Rows { rows: again, extra })
        }
        Ok(Output::NodeFloats {
            values,
            ran_iterations,
            did_converge,
        }) => {
            let ids = with_projection!(graph, p => p.ids_vec(mem))?;
            let rows: Vec<Vec<Value>> = ids
                .iter()
                .zip(&values)
                .map(|(id, x)| vec![Value::Int(id.cast_signed()), Value::Float(*x)])
                .collect();
            oracle::dump(e.stream, key, &shown, positional, Ok(&rows));
            oracle::check(e.stream, key, Ok(&rows));
            Ok(Output::NodeFloats {
                values,
                ran_iterations,
                did_converge,
            })
        }
        Err(err) => {
            oracle::dump(e.stream, key, &shown, positional, Err(&err));
            oracle::check(e.stream, key, Err(err.code()));
            Err(err)
        }
    }
}

/// The rows of an entry with one float per node (PageRank's).
#[allow(
    clippy::too_many_arguments,
    reason = "the parts of one run, handed over once"
)]
fn node_floats(
    e: &Entry,
    mode: AlgoMode,
    cx: &mut ReadContext<'_>,
    held: Held,
    g: &crate::storage::graph::Graph,
    cfg: &Config,
    ids: Vec<u64>,
    values: Vec<f64>,
    (ran_iterations, did_converge): (Option<u64>, Option<bool>),
    (pre, compute): (Value, Value),
) -> Result<Rows, Error> {
    match mode {
        AlgoMode::Stream => Ok(stream_rows(ids, values, held)),
        AlgoMode::Write => {
            let _arrays = held;
            let writing = Instant::now();
            let written = write_back(|| {
                write_node_values(
                    cx,
                    g,
                    cfg,
                    ids.iter()
                        .zip(&values)
                        .map(|(id, x)| (*id, Value::Float(*x))),
                )
            })?;
            // The values are written, so their array is sorted, and the
            // sort's second array takes the place of the identifiers in
            // `held`.
            drop(ids);
            let distribution = if e.write_columns.contains(&"centralityDistribution") {
                let check = cx.st.check.clone();
                let go_on = || check.as_ref().is_none_or(|c| c(0).is_ok());
                let go_on: &dyn Fn() -> bool = &go_on;
                let record = distribution(values, &mut Pace::new(go_on));
                cx.check()?;
                record
            } else {
                Value::Null
            };
            let summary = Summary {
                written,
                rels_written: 0,
                edge_props_written: 0,
                ran_iterations,
                did_converge,
                distribution,
                pre,
                compute,
                write: millis(writing),
                config: cfg.record(),
                extra: &[],
            };
            let row = e
                .write_columns
                .iter()
                .map(|c| summary.column(c))
                .collect::<Vec<_>>();
            Ok(Box::new(std::iter::once(Ok(row))))
        }
    }
}

/// The stream rows of one float per node: `(nodeId, value)`, in element
/// identifier order. `held` is the reservation of the two arrays, released
/// with the rows.
fn stream_rows(ids: Vec<u64>, values: Vec<f64>, held: Held) -> Rows {
    Box::new(ids.into_iter().zip(values).map(move |(id, x)| {
        let _ = &held;
        Ok(vec![Value::Int(id.cast_signed()), Value::Float(x)])
    }))
}

/// Runs the write-back `f`. Under test, records the calling thread's
/// transient heap peak while it runs: the peak less what is still
/// allocated when it ends ([`write_spy::HEAP`]).
fn write_back<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    {
        let mut out = None;
        let info = allocation_counter::measure(|| out = Some(f()));
        // Transient: what the pool's frames and the write set still hold
        // afterwards is not counted.
        let kept = u64::try_from(info.bytes_current).unwrap_or(0);
        write_spy::HEAP.with(|c| c.set(info.bytes_max.saturating_sub(kept)));
        out.expect("the write-back ran")
    }
    #[cfg(not(test))]
    f()
}

/// Test hook of the write-back (rmp #91).
#[cfg(test)]
pub(crate) mod write_spy {
    use std::cell::Cell;

    thread_local! {
        /// The transient heap peak of the last write-back on this thread,
        /// in bytes.
        pub(crate) static HEAP: Cell<u64> = const { Cell::new(0) };
    }
}

/// The statement context of a write mode, for the write operators'
/// helpers.
fn op_cx<'a>(cx: &'a mut ReadContext<'_>) -> Cx<'a> {
    Cx {
        tx: cx.tx,
        st: cx.st,
    }
}

/// The written elements of a write mode on the working graph
/// ([`Written`]), with the whole operator quota.
fn written(cx: &mut ReadContext<'_>) -> Written {
    let graph = cx.graph;
    Written::new(&op_cx(cx), graph, 1)
}

/// Sets property `writeProperty` of each node of `values` to its value,
/// through the caller's write set, as `values` yields them: no list of the
/// pairs is built (rmp #91). Returns the number of nodes written.
fn write_node_values(
    cx: &mut ReadContext<'_>,
    g: &crate::storage::graph::Graph,
    cfg: &Config,
    values: impl Iterator<Item = (u64, Value)>,
) -> Result<u64, Error> {
    let name = cfg.str(config::WRITE_PROPERTY).unwrap_or_default();
    let key = cx.tx.token(TokenKind::PropertyKey, name)?;
    let mut written = written(cx);
    for (i, (id, x)) in values.enumerate() {
        if i % crate::query::exec::CHECK_EVERY == 0 {
            cx.check()?;
        }
        let Some((labels, mut props)) = cx.tx.node(g, id)? else {
            continue;
        };
        props.retain(|(k, _)| *k != key);
        props.push((key, x));
        cx.tx.set_node(g, id, &labels, &props)?;
        cx.st.counters.properties_set += 1;
        written.push(&mut op_cx(cx), &Value::Node(id))?;
    }
    check_closed(cx, g, &mut written)?;
    Ok(written.count())
}

/// Checks a closed graph type against the elements a write mode wrote,
/// as a `SET` or `INSERT` checks it.
fn check_closed(
    cx: &mut ReadContext<'_>,
    g: &crate::storage::graph::Graph,
    written: &mut Written,
) -> Result<(), Error> {
    let graph = cx.graph;
    written.check(&mut op_cx(cx), g, graph)
}

/// The node element identifier in a row's column.
fn row_node(v: &Value) -> Option<u64> {
    match v {
        Value::Int(i) => Some(i.cast_unsigned()),
        Value::Node(id) => Some(*id),
        _ => None,
    }
}

/// Writes what `rows` describe (module documentation); returns the node
/// properties, relationships and relationship properties written.
fn write_rows(
    cx: &mut ReadContext<'_>,
    g: &crate::storage::graph::Graph,
    cfg: &Config,
    kind: WriteKind,
    rows: &mut dyn Iterator<Item = Vec<Value>>,
) -> Result<(u64, u64, u64), Error> {
    match kind {
        WriteKind::NodeMap { id, map } => {
            let mut written = 0;
            let mut nodes = self::written(cx);
            for (i, r) in rows.enumerate() {
                if i % crate::query::exec::CHECK_EVERY == 0 {
                    cx.check()?;
                }
                let (Some(node), Value::Record(fields)) = (row_node(&r[id]), &r[map]) else {
                    continue;
                };
                let Some((labels, mut props)) = cx.tx.node(g, node)? else {
                    continue;
                };
                for (k, v) in fields.iter() {
                    let key = cx.tx.token(TokenKind::PropertyKey, k)?;
                    props.retain(|(p, _)| *p != key);
                    props.push((key, v.clone()));
                    cx.st.counters.properties_set += 1;
                    written += 1;
                }
                cx.tx.set_node(g, node, &labels, &props)?;
                nodes.push(&mut op_cx(cx), &Value::Node(node))?;
            }
            check_closed(cx, g, &mut nodes)?;
            Ok((written, 0, 0))
        }
        WriteKind::NodeField { id, map, field } => {
            let values = rows.filter_map(|r| {
                let Value::Record(fields) = &r[map] else {
                    return None;
                };
                let v = fields.iter().find(|(k, _)| &**k == field)?.1.clone();
                Some((row_node(&r[id])?, v))
            });
            Ok((write_node_values(cx, g, cfg, values)?, 0, 0))
        }
        WriteKind::RelsProp { src, dst, value } => {
            let name = cfg.str(WRITE_RELATIONSHIP_TYPE).unwrap_or_default();
            let ty = cx.tx.token(TokenKind::EdgeType, name)?;
            let prop = cfg.str(config::WRITE_PROPERTY).unwrap_or_default();
            let key = cx.tx.token(TokenKind::PropertyKey, prop)?;
            let mut written = self::written(cx);
            for (i, r) in rows.enumerate() {
                if i % crate::query::exec::CHECK_EVERY == 0 {
                    cx.check()?;
                }
                let (Some(a), Some(b)) = (row_node(&r[src]), row_node(&r[dst])) else {
                    continue;
                };
                let id = cx.tx.create_edge(g, a, b, ty, &[(key, r[value].clone())])?;
                cx.st.counters.edges_created += 1;
                cx.st.counters.properties_set += 1;
                written.push(&mut op_cx(cx), &Value::Edge(id))?;
            }
            check_closed(cx, g, &mut written)?;
            Ok((0, written.count(), 0))
        }
        WriteKind::NodeList { ids, value } => {
            // One row's list at a time: the pairs of a row, never all of
            // them.
            let values = rows.flat_map(|r| match &r[ids] {
                Value::List(l) => l
                    .iter()
                    .filter_map(|v| Some((row_node(v)?, r[value].clone())))
                    .collect(),
                _ => Vec::new(),
            });
            Ok((write_node_values(cx, g, cfg, values)?, 0, 0))
        }
        WriteKind::NodeProp { id, value } => {
            let values = rows.filter_map(|r| Some((row_node(&r[id])?, r[value].clone())));
            Ok((write_node_values(cx, g, cfg, values)?, 0, 0))
        }
        WriteKind::Levels { id, levels, value } => {
            let column = if cfg.bool("includeIntermediateCommunities") {
                levels
            } else {
                value
            };
            let values = rows.filter_map(|r| Some((row_node(&r[id])?, r[column].clone())));
            Ok((write_node_values(cx, g, cfg, values)?, 0, 0))
        }
        WriteKind::PathRels { .. } | WriteKind::Rels { .. } => {
            let name = cfg.str(WRITE_RELATIONSHIP_TYPE).unwrap_or_default();
            let ty = cx.tx.token(TokenKind::EdgeType, name)?;
            let (path, cycle) = match kind {
                WriteKind::PathRels { cycle } => (true, cycle),
                _ => (false, None),
            };
            let with_ids = path && cfg.bool("writeNodeIds");
            let with_costs = path && cfg.bool("writeCosts");
            let negative_cycles = cycle.is_some() && cfg.bool("writeNegativeCycles");
            let mut keys = Vec::new();
            for k in ["totalCost", "nodeIds", "costs"] {
                keys.push(if path {
                    cx.tx.token(TokenKind::PropertyKey, k)?
                } else {
                    0
                });
            }
            let (src, dst) = match kind {
                WriteKind::Rels { src, dst } => (src, dst),
                _ => (1, 2),
            };
            let mut written = self::written(cx);
            for (i, r) in rows.enumerate() {
                if i % crate::query::exec::CHECK_EVERY == 0 {
                    cx.check()?;
                }
                if let Some(c) = cycle
                    && r[c] == Value::Bool(true)
                    && !negative_cycles
                {
                    continue;
                }
                let (Some(a), Some(b)) = (row_node(&r[src]), row_node(&r[dst])) else {
                    continue;
                };
                let mut props = Vec::new();
                if path {
                    props.push((keys[0], r[3].clone()));
                    if with_ids {
                        props.push((keys[1], r[4].clone()));
                    }
                    if with_costs {
                        props.push((keys[2], r[5].clone()));
                    }
                }
                let id = cx.tx.create_edge(g, a, b, ty, &props)?;
                cx.st.counters.edges_created += 1;
                cx.st.counters.properties_set += props.len() as u64;
                written.push(&mut op_cx(cx), &Value::Edge(id))?;
            }
            check_closed(cx, g, &mut written)?;
            Ok((0, written.count(), 0))
        }
        WriteKind::EdgeFlag { edge } => {
            let name = cfg.str(config::WRITE_PROPERTY).unwrap_or_default();
            let key = cx.tx.token(TokenKind::PropertyKey, name)?;
            let mut written = self::written(cx);
            for (i, r) in rows.enumerate() {
                if i % crate::query::exec::CHECK_EVERY == 0 {
                    cx.check()?;
                }
                let Value::Int(e) = r[edge] else {
                    continue;
                };
                let id = e.cast_unsigned();
                let Some(rec) = cx.tx.edge(g, id)? else {
                    continue;
                };
                let mut props = rec.props;
                props.retain(|(k, _)| *k != key);
                props.push((key, Value::Bool(true)));
                cx.tx.set_edge(g, id, &props)?;
                cx.st.counters.properties_set += 1;
                written.push(&mut op_cx(cx), &Value::Edge(id))?;
            }
            check_closed(cx, g, &mut written)?;
            Ok((0, 0, written.count()))
        }
    }
}

/// What a write mode's summary row is built from.
struct Summary<'a> {
    written: u64,
    rels_written: u64,
    edge_props_written: u64,
    ran_iterations: Option<u64>,
    did_converge: Option<bool>,
    distribution: Value,
    pre: Value,
    compute: Value,
    write: Value,
    config: Value,
    /// The entry's own columns ([`Output::Rows`]).
    extra: &'a [(&'static str, Value)],
}

impl Summary<'_> {
    /// The value of summary column `c` (module documentation).
    fn column(&self, c: &str) -> Value {
        let int = |x: u64| Value::Int(i64::try_from(x).unwrap_or(i64::MAX));
        // The entry's own value of a column comes first (an iterative
        // row-output entry gives `ranIterations` and `didConverge`).
        if let Some((_, v)) = self.extra.iter().find(|(k, _)| *k == c) {
            return v.clone();
        }
        match c {
            "nodePropertiesWritten" => int(self.written),
            "relationshipsWritten" => int(self.rels_written),
            "relationshipPropertiesWritten" => int(self.edge_props_written),
            "ranIterations" => self.ran_iterations.map_or(Value::Null, int),
            "didConverge" => self.did_converge.map_or(Value::Null, Value::Bool),
            "centralityDistribution" => self.distribution.clone(),
            "preProcessingMillis" => self.pre.clone(),
            "computeMillis" => self.compute.clone(),
            "postProcessingMillis" => Value::Int(0),
            "writeMillis" => self.write.clone(),
            "configuration" => self.config.clone(),
            other => self
                .extra
                .iter()
                .find(|(k, _)| *k == other)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("no summary value for the column {other}")),
        }
    }
}

/// `centralityDistribution` of `xs` (module documentation), which it sorts
/// with [`structure::sort_paced`]: the caller reserves the second array of
/// that sort, as long as `xs`. When `pace` stops, the record is meaningless
/// and the caller fails with the check's error.
fn distribution<G: Gate>(mut xs: Vec<f64>, pace: &mut Pace<G>) -> Value {
    xs.retain(|x| !x.is_nan());
    let field = |k: &str, v: f64| (Arc::<str>::from(k), Value::Float(v));
    if xs.is_empty() {
        return Value::Record(Vec::new().into());
    }
    let mean = xs.iter().sum::<f64>() / xs.len() as f64;
    if !structure::sort_paced(&mut xs, pace, f64::total_cmp) {
        return Value::Null;
    }
    let at = |p: f64| {
        let rank = (p / 100.0 * xs.len() as f64).ceil() as usize;
        xs[rank.clamp(1, xs.len()) - 1]
    };
    Value::Record(
        vec![
            field("min", xs[0]),
            field("mean", mean),
            field("max", xs[xs.len() - 1]),
            field("p50", at(50.0)),
            field("p75", at(75.0)),
            field("p90", at(90.0)),
            field("p95", at(95.0)),
            field("p99", at(99.0)),
            field("p999", at(99.9)),
        ]
        .into(),
    )
}

/// The memory check of every run under test (rmp #95 acceptance): the
/// bytes the run's reservations added at their peak cover the heap the
/// run grew by, measured by the allocation counter on the calling thread
/// (with what the workers left allocated) plus the worker threads' peaks
/// beyond that (`sched::probe::Heap`), within
/// [`mem_check::TOLERANCE`]. Reservations are counted by their guards
/// (`MemoryAccountant::guarded_peak`), not by the accountant's total, in
/// which the pool's evictions release frame charges as a reservation
/// takes their place; the pool's slot buffers, which evictions free and
/// misses allocate, are kept out of the heap count
/// (`storage::memory::UNCOUNTED_RUNS`, rmp #132). While
/// [`mem_check::RECORD`] is set, each run's figures are appended to it
/// (`c_alg`, design Q5 §5.5).
#[cfg(test)]
pub(crate) mod mem_check {
    use super::{Entry, Mem};

    /// Heap growth a run may have beyond its reservations: fixed-size
    /// buffers no reservation names (the block buffers of array readers,
    /// 4 KiB each; scan chunks; the spools' record buffers; the scheduler's
    /// per-block result slots and thread names).
    pub(crate) const TOLERANCE: u64 = 256 << 10;

    /// The figures of one run ([`RECORD`]).
    #[derive(Debug, Clone)]
    pub(crate) struct Figures {
        pub(crate) n: usize,
        pub(crate) reserved: u64,
        pub(crate) heap: u64,
        /// The growth of the run's own reservation ([`Mem::reserved`])
        /// during the computation: its node state, without the output
        /// spool's workspace or other guards (the RAM-bound test, rmp #96).
        pub(crate) state: u64,
    }

    /// When `Some`, every run appends its figures (the `c_alg` measurement,
    /// `tests_exit::lab_c_alg`).
    pub(crate) static RECORD: std::sync::Mutex<Option<Vec<Figures>>> = std::sync::Mutex::new(None);

    /// The bytes reservation guards held when a run started.
    pub(crate) struct Window {
        guarded: u64,
        /// [`Mem::reserved`] when the run started.
        held: u64,
    }

    impl Window {
        pub(crate) fn start(mem: &Mem<'_>) -> Window {
            let a = &mem.tx.engine().core().accountant;
            a.reset_guarded_peak();
            super::sched::probe::take_worker_heap();
            crate::storage::memory::UNCOUNTED_RUNS
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Window {
                guarded: a.guarded(),
                held: mem.reserved(),
            }
        }

        /// Checks and records the run of entry `e` on `n` nodes and `m`
        /// edges whose calling thread's heap peak was `heap`.
        ///
        /// # Panics
        ///
        /// When the heap growth exceeds the reservation and the tolerance.
        pub(crate) fn finish(self, mem: &Mem<'_>, e: &Entry, n: usize, m: usize, heap: u64) {
            crate::storage::memory::UNCOUNTED_RUNS
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            let reserved = mem
                .tx
                .engine()
                .core()
                .accountant
                .guarded_peak()
                .saturating_sub(self.guarded);
            let main = heap;
            let workers = super::sched::probe::take_worker_heap();
            let heap = main + workers;
            if let Some(r) = RECORD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut()
            {
                r.push(Figures {
                    n,
                    reserved,
                    heap,
                    state: mem.reserved().saturating_sub(self.held),
                });
            }
            // A trace sink keeps a text per step, which no reservation
            // covers (tests only).
            if super::trace::on() {
                return;
            }
            assert!(
                heap <= reserved + TOLERANCE,
                "{}: the run grew the heap by {heap} bytes ({main} on the calling thread, \
                 {workers} on the workers), its reservations by {reserved} (n = {n}, m = {m})",
                e.stream
            );
        }
    }
}

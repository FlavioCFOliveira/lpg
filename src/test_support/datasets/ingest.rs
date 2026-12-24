//! Ingestion of a prepared dataset and the equivalence oracle (TS-30
//! Datasets: Bulk path, Parallel path, Equivalence oracle).
//!
//! - **Bulk** ([`ingest_bulk`]): one [`ImportRequest`] with
//!   [`ImportMode::FastLoad`] into an empty graph (TS-26 steps 1 to 7).
//! - **Parallel** ([`ingest_parallel`]): two phases (rmp #108 DECISION
//!   1170). **Nodes:** *K* sessions import the balanced, disjoint node
//!   parts of [`Prepared::node_partitions`] at once, each by one
//!   [`ImportMode::Transactional`] request. **Edges:** once every node
//!   part has committed, *K* sessions create the edges at once, each its
//!   balanced share, in batches of `batch` edges, each in one
//!   serializable transaction of one statement per edge shape
//!   ([`batch_statements`]), each
//!   `FOR r IN $rows MATCH (a {key: r.s}), (b {key: r.e}) INSERT (a)-[:T {…}]->(b)`
//!   over the shape's edges as a list of records, which finds the
//!   endpoints by their key property. A statement whose text does not
//!   depend on the batch keeps the statements few (a test run that spills
//!   at every chance opens files for each statement, rmp #108 FINDING)
//!   and its cost per edge constant: the earlier statements of at most 16
//!   patterns per edge pair were 3.5 % slower on the 1 M-edge load (rmp
//!   #172 TEST). The importer
//!   connects an edge only to nodes of its own request (FR-IMP-005,
//!   FINDING 1132), so edges cannot be split across import requests. A
//!   node import or an edge batch is run again after a serialization
//!   failure (25N11) or a deadlock (50N05), the two errors that abort a
//!   transaction for its concurrency alone (TS-15). With
//!   [`ParallelOptions::key_index`], a Range index on the key property of
//!   each labelled ID space is created once the nodes have committed and
//!   waited for until it is online, before the first edge batch (sprint 9
//!   DECISION 138), so that each endpoint `MATCH` is an index seek
//!   instead of a label scan. The edge rows are read
//!   by the importer's own CSV reader (`ops::bulk::csv::read_file` and
//!   `edge_record`), so their identifiers and properties are typed as the
//!   bulk path types them. Each session's share is streamed from the
//!   merged files by its own [`EdgeReader`] on the blocking pool, at
//!   most one batch ahead of the session, so the edge phase holds
//!   O(*K* × `batch`) edges whatever the dataset's size (rmp #109
//!   FINDING 1239); a reader skips the files before its share and the
//!   records of its first file before its share.
//! - **Oracle** ([`GraphDigest`]): node and edge counts, per label and per
//!   type, and a digest of every element's content hash in sorted order,
//!   which does not depend on element identifiers. It is computed while
//!   the elements are read, holding one hash per element, so that a graph
//!   of millions of elements fits. Lucene compares two indexes
//!   element by element the same way (`LuceneTestCase.assertReaderEquals`
//!   @ `3d903e3`, Apache-2.0).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::r#gen::names::quote;
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};
use tokio::sync::RwLock;

use super::super::random::{fmix64, murmur3};
use super::super::{OWNER, TestContext};
use super::catalogue::Tier;
use super::prepare::{CsvSet, Prepared, Table, TableKind, id_space};
use crate::error::Error;
use crate::ops::bulk::csv::{Opts, edge_record, read_file};
use crate::ops::bulk::export::{each_edge, each_node};
use crate::ops::bulk::{IdType, ImportMode, ImportRequest, ImportSummary, InputFile};
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::types::Value;
use crate::types::lexical::{NoContents, annotated};
use crate::{Database, Entity, IndexKind, Parameters, Session, Transaction, TransactionOptions};

/// How many times a node part or an edge batch is run again after a
/// concurrency abort before the parallel path fails: far above
/// [`ALONE_AFTER`], after which no other session of the load is in its way.
pub(crate) const MAX_RETRIES: u32 = 100;

/// How many times it is run again beside the other sessions before it runs
/// alone. Batches that take the locks of the same few nodes in different
/// orders deadlock again and again, and FR-TX-007 aborts whichever request
/// closes the cycle, so none is sure to get through: at *K* = 7 one batch of
/// the LDBC SNB data lost more than 100 times (rmp #396).
const ALONE_AFTER: u32 = 10;

/// The import request of `set`'s files of `p`'s tables into the graph at
/// `graph`, the report `report` in `reports`.
#[must_use]
pub(crate) fn request(
    p: &Prepared,
    set: &CsvSet,
    graph: &str,
    mode: ImportMode,
    reports: &Path,
    report: &str,
) -> ImportRequest {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for (t, table) in p.tables.iter().enumerate() {
        if set.rows[t] == 0 {
            continue;
        }
        let mut f = InputFile::new(&format!("{}.csv", table.name));
        match &table.kind {
            TableKind::Nodes { labels } => {
                f.labels.clone_from(labels);
                nodes.push(f);
            }
            TableKind::Edges { ty } => {
                f.edge_type = Some(ty.clone());
                edges.push(f);
            }
        }
    }
    let mut r = ImportRequest::csv(graph, &set.dir, nodes, edges, report);
    r.mode = mode;
    r.id_type = p.id_type;
    r.report_location = reports.to_path_buf();
    r
}

/// Loads every merged file of `p` into the empty graph at `graph` by one
/// fast load (TS-30 Datasets, Bulk path).
///
/// # Errors
///
/// The import's error.
pub(crate) async fn ingest_bulk(
    s: &Session,
    p: &Prepared,
    graph: &str,
    reports: &Path,
) -> Result<ImportSummary, Error> {
    let report = format!("bulk-{}.jsonl", graph.replace('/', "_"));
    s.import(request(
        p,
        &p.merged,
        graph,
        ImportMode::FastLoad,
        reports,
        &report,
    ))
    .await
}

/// What the parallel path did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParallelSummary {
    /// The sessions that imported nodes, at most *K*.
    pub(crate) parts: usize,
    pub(crate) nodes: u64,
    pub(crate) edges: u64,
    /// Node imports run again after a concurrency abort.
    pub(crate) node_retries: u64,
    /// Edge batches run again after a concurrency abort.
    pub(crate) edge_retries: u64,
    /// The time slept before those retries ([`retry_delay`]).
    pub(crate) backoff: std::time::Duration,
    /// The edges each of the *K* edge sessions created.
    pub(crate) session_edges: Vec<u64>,
    /// The key indexes created before the edge phase.
    pub(crate) key_indexes: usize,
}

/// Whether `e` aborted a transaction for its concurrency alone: a
/// serialization failure or a deadlock (TS-15), or a refusal by the memory
/// cap, whose last bytes the other sessions' transactions may hold (TS-08
/// First come). A transaction that the cap can never hold is refused at
/// every retry, and still fails the load.
fn concurrency_abort(e: &Error) -> bool {
    matches!(e.code(), "25N11" | "50N05" | "51N72")
}

/// How the edge statements find a node of one ID space: by its key
/// property (the name of its `key:ID(Space)` column) and, when every node
/// table of the space gives one, a label.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct NodeKey {
    pub(crate) property: String,
    pub(crate) label: Option<String>,
}

/// The [`NodeKey`] of each ID space of `tables`: the property of its
/// `:ID` column and the first label, in sorted order, that every node
/// table of the space gives by its file.
///
/// # Errors
///
/// A message if a node table's `:ID` column names no property, or if two
/// ID spaces have the same key: the edge statements could not tell their
/// nodes apart.
pub(crate) fn node_keys(tables: &[Table]) -> Result<BTreeMap<String, NodeKey>, String> {
    let mut by_space: BTreeMap<String, (String, Option<BTreeSet<String>>)> = BTreeMap::new();
    for t in tables {
        let TableKind::Nodes { labels } = &t.kind else {
            continue;
        };
        let field = &t.header[0];
        let space = id_space(field, ":ID").expect("checked by the preparation");
        let property = &field[..field.find(":ID").expect("an :ID field")];
        if property.is_empty() {
            return Err(format!(
                "table {}: the parallel path finds nodes by their key, so its :ID column must name a property",
                t.name
            ));
        }
        let labels: BTreeSet<String> = labels.iter().cloned().collect();
        let entry = by_space
            .entry(space.to_owned())
            .or_insert_with(|| (property.to_owned(), None));
        if entry.0 != property {
            return Err(format!(
                "ID space {space:?} has the key properties {:?} and {property:?}",
                entry.0
            ));
        }
        entry.1 = Some(match entry.1.take() {
            None => labels,
            Some(common) => common.intersection(&labels).cloned().collect(),
        });
    }
    let keys: BTreeMap<String, NodeKey> = by_space
        .into_iter()
        .map(|(space, (property, labels))| {
            let label = labels.and_then(|l| l.into_iter().next());
            (space, NodeKey { property, label })
        })
        .collect();
    let mut seen = BTreeSet::new();
    for (space, key) in &keys {
        if !seen.insert(key) {
            return Err(format!(
                "ID space {space:?} has the key {key:?} of another space: the edge statements cannot tell their nodes apart"
            ));
        }
    }
    Ok(keys)
}

/// One edge of the parallel path: its endpoints by key and its content.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EdgeRow {
    pub(crate) start: (Arc<NodeKey>, Value),
    pub(crate) end: (Arc<NodeKey>, Value),
    pub(crate) ty: Arc<str>,
    pub(crate) props: Vec<(String, Value)>,
}

/// The pattern of a node with key `key` equal to the expression `value`,
/// bound to `var`.
fn node_pattern(var: &str, key: &NodeKey, value: &str) -> String {
    let label = key
        .label
        .as_deref()
        .map(quote)
        .map_or(String::new(), |l| format!(":{l}"));
    format!("({var}{label} {{{}: {value}}})", quote(&key.property))
}

/// The edges of `p`'s merged edge files, in table and row order, read and
/// typed by the importer's own reader with the delimiters and identifier
/// type of the import request, streamed: [`EdgeReader::read`] reads one
/// range of them in batches, holding one batch at a time.
pub(crate) struct EdgeReader {
    keys: BTreeMap<String, Arc<NodeKey>>,
    req: ImportRequest,
    opts: Opts,
    /// The rows of each edge file of `req`, from the merge's `ROWS`.
    rows: Vec<u64>,
}

impl EdgeReader {
    /// The reader of `p`'s edges.
    ///
    /// # Errors
    ///
    /// The errors of [`node_keys`].
    pub(crate) fn new(p: &Prepared) -> Result<EdgeReader, String> {
        let keys = node_keys(&p.tables)?
            .into_iter()
            .map(|(space, key)| (space, Arc::new(key)))
            .collect();
        let req = request(
            p,
            &p.merged,
            "/",
            ImportMode::Transactional,
            Path::new("."),
            "-",
        );
        let opts = Opts {
            array: char::from(req.array_delimiter),
            ids: req.id_type,
        };
        // `request` lists the edge tables with rows, in table order.
        let rows = p
            .tables
            .iter()
            .zip(&p.merged.rows)
            .filter(|(t, r)| matches!(t.kind, TableKind::Edges { .. }) && **r > 0)
            .map(|(_, r)| *r)
            .collect();
        Ok(EdgeReader {
            keys,
            req,
            opts,
            rows,
        })
    }

    /// The number of edges.
    #[must_use]
    pub(crate) fn len(&self) -> u64 {
        self.rows.iter().sum()
    }

    /// Calls `sink` with the edges of `range` (indexes in table and row
    /// order) in batches of `batch` edges, the last one shorter, until
    /// `sink` returns `false`. A file before or after the range is not
    /// opened; the records of the range's first file before the range are
    /// read and skipped.
    ///
    /// # Errors
    ///
    /// A message for a file that cannot be read, an invalid record, or an
    /// endpoint in an ID space without node table.
    ///
    /// # Panics
    ///
    /// If `batch` is 0.
    pub(crate) fn read(
        &self,
        range: std::ops::Range<u64>,
        batch: usize,
        sink: &mut dyn FnMut(Vec<EdgeRow>) -> bool,
    ) -> Result<(), String> {
        assert!(batch > 0, "a batch holds an edge");
        if range.is_empty() {
            return Ok(());
        }
        let mut types: BTreeMap<String, Arc<str>> = BTreeMap::new();
        let cap = usize::try_from(range.end - range.start).map_or(batch, |n| n.min(batch));
        let mut pending = Vec::with_capacity(cap);
        let mut stopped = false;
        let mut base = 0u64;
        for (file, &rows) in self.req.edges.iter().zip(&self.rows) {
            let first = base;
            base += rows;
            if stopped || base <= range.start || first >= range.end {
                continue;
            }
            let path = self.req.location.join(&file.name);
            let name: Arc<str> = Arc::from(file.name.as_str());
            let reader =
                std::fs::File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
            let mut at = first;
            // The first error of this file's edges; the reader stops there.
            let mut failure: Option<String> = None;
            let end = |(space, id): &(String, String)| -> Result<(Arc<NodeKey>, Value), String> {
                let key = self.keys.get(space).ok_or_else(|| {
                    format!("{}: ID space {space:?} has no node table", path.display())
                })?;
                let value = match self.req.id_type {
                    IdType::String => Value::string(id),
                    // The reader gives an integer identifier in decimal form.
                    IdType::Integer => Value::Int(id.parse().expect("a decimal integer")),
                };
                Ok((key.clone(), value))
            };
            let read = read_file(
                std::io::BufReader::new(reader),
                &name,
                self.req.delimiter,
                &mut |fields, line, item| {
                    let i = at;
                    at += 1;
                    if i < range.start {
                        return Ok(());
                    }
                    let row = item
                        .and_then(|values| {
                            edge_record(file, &name, fields, line, &values, self.opts)
                        })
                        .map_err(|i| format!("{}: {:?}: {}", path.display(), i.pos, i.error))
                        .and_then(|e| {
                            let ty = types
                                .entry(e.ty)
                                .or_insert_with_key(|t| Arc::from(t.as_str()))
                                .clone();
                            Ok(EdgeRow {
                                start: end(&e.start)?,
                                end: end(&e.end)?,
                                ty,
                                props: e.props,
                            })
                        });
                    match row {
                        Ok(row) => pending.push(row),
                        Err(e) => {
                            failure = Some(e);
                            return Err(crate::api::internal("stop"));
                        }
                    }
                    let last = i + 1 == range.end;
                    if pending.len() == batch || last {
                        let full = std::mem::replace(&mut pending, Vec::with_capacity(cap));
                        if !sink(full) || last {
                            stopped = true;
                            return Err(crate::api::internal("stop"));
                        }
                    }
                    Ok(())
                },
            );
            if let Some(e) = failure {
                return Err(e);
            }
            match read {
                Ok(()) => {}
                Err(_) if stopped => {}
                Err(e) => return Err(format!("read {}: {e}", path.display())),
            }
        }
        if !stopped && !pending.is_empty() {
            sink(pending);
        }
        Ok(())
    }
}

/// The statements that create the edges `rows` in the graph at `graph`:
/// one `FOR` statement per edge shape ([`for_statements`], rmp #172).
#[must_use]
pub(crate) fn batch_statements(graph: &str, rows: &[EdgeRow]) -> Vec<(String, Parameters)> {
    for_statements(graph, rows)
}

/// The shape of an edge row: what its statement's text depends on.
type Shape = (Arc<NodeKey>, Arc<NodeKey>, Arc<str>, Vec<String>);

/// The statements that create the edges `rows` in the graph at `graph`
/// with `FOR` over a list (rmp #172): one statement per shape (endpoint
/// labels and key properties, edge type, property keys), in order of each
/// shape's first edge, `FOR r IN $rows MATCH (a {key: r.s}), (b {key: r.e})
/// INSERT (a)-[:T {k: r.p0, …}]->(b)`, with the shape's edges as a list of
/// records `{s, e, p0, …}` in batch order. The text does not depend on the
/// number of edges, as the LDBC and Memgraph loaders send one `UNWIND`
/// statement per batch. Each key matches one node; an endpoint that
/// matches no node leaves its row without a match, which the equivalence
/// check reports.
fn for_statements(graph: &str, rows: &[EdgeRow]) -> Vec<(String, Parameters)> {
    let mut order: Vec<Shape> = Vec::new();
    let mut groups: BTreeMap<Shape, Vec<Value>> = BTreeMap::new();
    for r in rows {
        let shape: Shape = (
            r.start.0.clone(),
            r.end.0.clone(),
            r.ty.clone(),
            r.props.iter().map(|(k, _)| k.clone()).collect(),
        );
        let mut fields: Vec<(Arc<str>, Value)> = Vec::with_capacity(2 + r.props.len());
        fields.push((Arc::from("s"), r.start.1.clone()));
        fields.push((Arc::from("e"), r.end.1.clone()));
        for (j, (_, v)) in r.props.iter().enumerate() {
            fields.push((Arc::from(format!("p{j}").as_str()), v.clone()));
        }
        let record = Value::Record(fields.into());
        match groups.get_mut(&shape) {
            Some(g) => g.push(record),
            None => {
                order.push(shape.clone());
                groups.insert(shape, vec![record]);
            }
        }
    }
    order
        .into_iter()
        .map(|shape| {
            let list = groups.remove(&shape).unwrap_or_default();
            let (start, end, ty, keys) = shape;
            let props = if keys.is_empty() {
                String::new()
            } else {
                let items: Vec<String> = keys
                    .iter()
                    .enumerate()
                    .map(|(j, k)| format!("{}: r.p{j}", quote(k)))
                    .collect();
                format!(" {{{}}}", items.join(", "))
            };
            let gql = format!(
                "USE {graph} FOR r IN $rows MATCH {}, {} INSERT (a)-[:{}{props}]->(b)",
                node_pattern("a", &start, "r.s"),
                node_pattern("b", &end, "r.e"),
                quote(&ty)
            );
            let params = Parameters::from([("rows".to_owned(), Value::List(list.into()))]);
            (gql, params)
        })
        .collect()
}

/// A test hook of the parallel path: given the graph and an edge batch,
/// a statement that another session runs and commits after the batch's
/// statements and before its commit, once per [`ingest_parallel`] call.
/// A write the batch has read makes its commit fail with 25N11, which
/// proves the retry of a batch.
pub(crate) type Interference = dyn Fn(&str, &[EdgeRow]) -> (String, Parameters) + Send + Sync;

/// The options of [`ingest_parallel`].
#[derive(Clone)]
pub(crate) struct ParallelOptions {
    /// The edges per batch: one transaction of the statements of
    /// [`batch_statements`]; at least 1.
    pub(crate) batch: usize,
    /// The most node rows one transactional node import holds; `None`
    /// imports each session's part in one transaction. A real dataset
    /// needs a bound: one transaction's write set must fit the memory cap
    /// (FR-LIM-007; rmp #109 FINDING).
    pub(crate) node_batch: Option<usize>,
    /// Whether a Range index on the key property of each ID space whose
    /// [`NodeKey`] has a label is created, and waited for until online,
    /// between the node and the edge phases (sprint 9 DECISION 138).
    pub(crate) key_index: bool,
    pub(crate) interference: Option<Arc<Interference>>,
    /// The seed of the retry delays ([`retry_delay`]), drawn from the
    /// test's seeded stream so that a run's delays are reproducible; each
    /// node part and each edge session derives its own stream from it.
    pub(crate) retry_seed: u64,
}

/// Creates the edges `batch` in the graph at `graph` by the statements of
/// [`batch_statements`] in one serializable transaction of `s`, with the interference
/// `interfere` by session `other` before its commit if given; returns the
/// edges it created.
async fn edge_batch(
    s: &Session,
    graph: &str,
    batch: &[EdgeRow],
    interfere: Option<(&Session, &Interference)>,
) -> Result<u64, Error> {
    let tx = s.begin(TransactionOptions::default()).await?;
    let mut created = 0;
    for (gql, params) in batch_statements(graph, batch) {
        match created_by(&tx, &gql, params).await {
            Ok(n) => created += n,
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(e);
            }
        }
    }
    if let Some((other, f)) = interfere {
        let (gql, params) = f(graph, batch);
        let mut st = other
            .execute(&gql, params)
            .await
            .unwrap_or_else(|e| panic!("the interference {gql}: {e}"));
        while st
            .next()
            .await
            .unwrap_or_else(|e| panic!("the interference {gql}: {e}"))
            .is_some()
        {}
    }
    tx.commit().await?;
    Ok(created)
}

/// Runs `gql` with `params` in `tx` and reads it to the end; returns the
/// edges it created.
async fn created_by(tx: &Transaction, gql: &str, params: Parameters) -> Result<u64, Error> {
    let mut st = tx.execute(gql, params).await?;
    while st.next().await?.is_some() {}
    Ok(st.summary().map_or(0, |s| s.counters.edges_created))
}

/// The delay before the first retry of a batch ([`retry_delay`]).
const RETRY_DELAY_INITIAL: std::time::Duration = std::time::Duration::from_millis(2);

/// The longest delay before a retry ([`retry_delay`]).
const RETRY_DELAY_MAX: std::time::Duration = std::time::Duration::from_secs(1);

/// The jitter of a retry delay, as a fraction of it ([`retry_delay`]).
const RETRY_DELAY_JITTER: f64 = 0.2;

/// The delay before retry `n` (0 for the first) of a batch that a
/// concurrency abort refused: [`RETRY_DELAY_INITIAL`] doubled at each
/// retry, at most [`RETRY_DELAY_MAX`], then drawn uniformly from `rng`
/// within ± [`RETRY_DELAY_JITTER`] of it. The Neo4j Java driver retries a
/// transaction the same way: initial delay doubled per retry, capped, with
/// a jitter factor of 0.2 (`ExponentialBackoffRetryLogic.java:48-50,
/// 130-134, 300-309`, neo4j/neo4j-java-driver @ `3b3fcfa`, Apache-2.0).
/// Retrying at once let the same edge batch lose 100 lock escalations in
/// a row at a 4 MiB cap (rmp #190 FINDING): the jitter makes concurrent
/// retries stop meeting at the same moment, and the growth bounds the
/// load while one writer holds the graph exclusively.
pub(crate) fn retry_delay(n: u32, rng: &mut ChaCha8Rng) -> std::time::Duration {
    let max = RETRY_DELAY_MAX.as_micros() as u64;
    let base = (RETRY_DELAY_INITIAL.as_micros() as u64)
        .saturating_mul(1u64 << n.min(32))
        .min(max);
    let jitter = (base as f64 * RETRY_DELAY_JITTER) as u64;
    std::time::Duration::from_micros(rng.random_range(base - jitter..=base + jitter))
}

/// The retry-delay stream of node part or edge session `which` of a load
/// with [`ParallelOptions::retry_seed`] `seed`.
fn retry_rng(seed: u64, which: u64) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(fmix64(seed ^ which.rotate_left(32)))
}

/// Runs `attempt` until it succeeds, again after each concurrency abort,
/// at most [`MAX_RETRIES`] times more, sleeping [`retry_delay`] before each
/// retry; returns its result, the number of retries and the time slept.
/// The sessions of a load share `gate`: an attempt runs beside theirs, and
/// alone after [`ALONE_AFTER`] retries.
async fn retrying<T, F: Future<Output = Result<T, Error>>>(
    gate: &RwLock<()>,
    rng: &mut ChaCha8Rng,
    mut attempt: impl FnMut(u32) -> F,
) -> Result<(T, u64, std::time::Duration), Error> {
    let (mut retries, mut slept) = (0u64, std::time::Duration::ZERO);
    for n in 0..=MAX_RETRIES {
        let result = if n > ALONE_AFTER {
            let _alone = gate.write().await;
            attempt(n).await
        } else {
            let _beside = gate.read().await;
            attempt(n).await
        };
        match result {
            Ok(v) => return Ok((v, retries, slept)),
            Err(e) if concurrency_abort(&e) && n < MAX_RETRIES => {
                let d = retry_delay(n, rng);
                tokio::time::sleep(d).await;
                slept += d;
                retries += 1;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the last attempt returns")
}

/// The `i`-th of `k` balanced contiguous runs of `0..n`.
fn share(n: usize, k: usize, i: usize) -> std::ops::Range<usize> {
    n * i / k..n * (i + 1) / k
}

/// Loads `p` into the graph at `graph` of `db` by the parallel path with
/// `k` sessions (TS-30 Datasets, Parallel path; module documentation):
/// the node parts by concurrent transactional imports, then the edges by
/// concurrent GQL batches.
///
/// # Errors
///
/// The first error other than a concurrency abort, or a node part or an
/// edge batch that still aborts after [`MAX_RETRIES`] retries; 50N00 for
/// a node partition or an edge file that cannot be read.
///
/// # Panics
///
/// If `k` or `opts.batch` is 0, or the interference fails.
pub(crate) async fn ingest_parallel(
    db: &Database,
    p: &Prepared,
    k: usize,
    graph: &str,
    reports: &Path,
    opts: &ParallelOptions,
) -> Result<ParallelSummary, Error> {
    assert!(
        k > 0 && opts.batch > 0,
        "K and the batch size are at least 1"
    );
    let failed = |e: String| crate::api::internal(&e);
    let gate = Arc::new(RwLock::new(()));
    // Nodes: each session imports its contiguous share of the node chunks,
    // one transactional import per chunk; the sessions run at once.
    let node_rows: u64 = p
        .tables
        .iter()
        .zip(&p.merged.rows)
        .filter(|(t, _)| matches!(t.kind, TableKind::Nodes { .. }))
        .map(|(_, r)| r)
        .sum();
    let chunks = match opts.node_batch {
        Some(b) => k.max(usize::try_from(node_rows.div_ceil(b as u64)).expect("a count")),
        None => k,
    };
    let parts = Arc::new(p.node_partitions(chunks).map_err(failed)?);
    let sessions = k.min(parts.len());
    let mut set = tokio::task::JoinSet::new();
    for i in 0..sessions {
        let s = db.session(OWNER, None, None).await?;
        let (p, parts, graph) = (p.clone(), parts.clone(), graph.to_owned());
        let reports = reports.to_path_buf();
        let (seed, gate) = (opts.retry_seed, gate.clone());
        set.spawn(async move {
            let (mut nodes, mut edges, mut retries) = (0u64, 0u64, 0u64);
            let mut slept = std::time::Duration::ZERO;
            for c in share(parts.len(), sessions, i) {
                let mut rng = retry_rng(seed, c as u64);
                let (sum, r, d) = retrying(&gate, &mut rng, |attempt| {
                    let report =
                        format!("parallel-{}-c{c}-a{attempt}.jsonl", graph.replace('/', "_"));
                    let req = request(
                        &p,
                        &parts[c],
                        &graph,
                        ImportMode::Transactional,
                        &reports,
                        &report,
                    );
                    let s = s.clone();
                    async move { s.import(req).await }
                })
                .await?;
                nodes += sum.nodes;
                edges += sum.edges;
                retries += r;
                slept += d;
            }
            Ok::<_, Error>((nodes, edges, retries, slept))
        });
    }
    let mut out = ParallelSummary {
        parts: sessions,
        ..ParallelSummary::default()
    };
    let mut first_error = None;
    while let Some(joined) = set.join_next().await {
        match joined.expect("an import task does not panic") {
            Ok((nodes, edges, retries, slept)) => {
                out.nodes += nodes;
                out.edges += edges;
                out.node_retries += retries;
                out.backoff += slept;
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    if let Some(e) = first_error {
        return Err(e);
    }

    // Key indexes, online before the first edge batch.
    if opts.key_index {
        let s = db.session(OWNER, None, None).await?;
        for key in node_keys(&p.tables).map_err(failed)?.values() {
            let Some(label) = &key.label else { continue };
            let id = s
                .create_index(
                    graph,
                    IndexKind::Range,
                    Entity::Node,
                    label,
                    &[key.property.as_str()],
                )
                .await?;
            let e = db.engine_handle();
            crate::api::blocking(move || e.wait_index(id))
                .await
                .expect("the blocking pool runs the wait")
                .map_err(Error::from)?;
            out.key_indexes += 1;
        }
    }

    // Edges: k balanced shares, each by its own session in batches. Each
    // share is streamed from the merged files by its own reader on the
    // blocking pool, at most one batch ahead of its session, so the edge
    // phase holds O(k × batch) edges, not the dataset's.
    let reader = Arc::new(EdgeReader::new(p).map_err(failed)?);
    let n = usize::try_from(reader.len()).expect("an edge count");
    let fired = Arc::new(AtomicBool::new(false));
    let other = match opts.interference {
        Some(_) => Some(db.session(OWNER, None, None).await?),
        None => None,
    };
    let mut set = tokio::task::JoinSet::new();
    for i in 0..k {
        let s = db.session(OWNER, None, None).await?;
        let (reader, graph, fired) = (reader.clone(), graph.to_owned(), fired.clone());
        let (batch, interference, other) = (opts.batch, opts.interference.clone(), other.clone());
        let gate = gate.clone();
        // Edge sessions' streams apart from the node parts'.
        let mut rng = retry_rng(opts.retry_seed, (1 << 63) | i as u64);
        set.spawn(async move {
            let mine = share(n, k, i);
            let range = mine.start as u64..mine.end as u64;
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<EdgeRow>, String>>(1);
            let feeder = tokio::task::spawn_blocking(move || {
                // A send fails once the session has stopped: the read ends.
                if let Err(e) = reader.read(range, batch, &mut |b| tx.send(Ok(b)).is_ok()) {
                    let _ = tx.send(Err(e));
                }
            });
            // The receiver is dropped when this block ends, which stops the
            // reader if the session stops early.
            let result = async move {
                let (mut created, mut retries) = (0u64, 0u64);
                let mut slept = std::time::Duration::ZERO;
                let mut rx = rx;
                loop {
                    let (back, next) = crate::api::blocking(move || {
                        let next = rx.recv();
                        (rx, next)
                    })
                    .await?;
                    rx = back;
                    // Every batch is read once the reader has hung up.
                    let Ok(chunk) = next else { break };
                    let chunk = chunk.map_err(|e| crate::api::internal(&e))?;
                    let (n, r, d) = retrying(&gate, &mut rng, |_| {
                        let interfere = match (&other, &interference) {
                            (Some(o), Some(f)) if !fired.swap(true, Ordering::Relaxed) => {
                                Some((o, &**f))
                            }
                            _ => None,
                        };
                        edge_batch(&s, &graph, &chunk, interfere)
                    })
                    .await?;
                    created += n;
                    retries += r;
                    slept += d;
                }
                Ok::<_, Error>((i, created, retries, slept))
            }
            .await;
            feeder.await.expect("the edge reader does not panic");
            result
        });
    }
    out.session_edges = vec![0; k];
    while let Some(joined) = set.join_next().await {
        match joined.expect("an edge task does not panic") {
            Ok((i, created, retries, slept)) => {
                out.edges += created;
                out.session_edges[i] = created;
                out.edge_retries += retries;
                out.backoff += slept;
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    eprintln!(
        "NOTE: parallel load of {graph} (K {k}): {} node-part and {} edge-batch retries after \
         a concurrency abort, {:.3} s of retry delays",
        out.node_retries,
        out.edge_retries,
        out.backoff.as_secs_f64()
    );
    first_error.map_or(Ok(out), Err)
}

/// The content of a graph that the equivalence oracle compares (TS-30
/// Datasets, Equivalence oracle).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphDigest {
    pub(crate) nodes: u64,
    pub(crate) edges: u64,
    /// Nodes per label; a node counts once for each of its labels.
    pub(crate) labels: BTreeMap<String, u64>,
    /// Edges per type.
    pub(crate) types: BTreeMap<String, u64>,
    /// A digest of every node's and edge's content, in sorted order.
    pub(crate) digest: u64,
}

/// Appends `text` with its length, so that no two sequences of texts give
/// the same bytes.
fn put(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u64).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// Appends the properties `props`, sorted by name, each value in its
/// annotated form (`<type name>:<lexical form>`, TS-21): exact for every
/// value, floats included.
fn put_props(out: &mut Vec<u8>, props: &[(String, Value)]) {
    let mut sorted: Vec<&(String, Value)> = props.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
    for (k, v) in sorted {
        put(out, k);
        put(out, &annotated(v, &NoContents));
    }
}

/// A node: its labels and properties.
pub(crate) type NodeContent = (Vec<String>, Vec<(String, Value)>);
/// An edge: its endpoints by index into the nodes, its type and
/// properties.
pub(crate) type EdgeContent = (usize, usize, String, Vec<(String, Value)>);

/// Builds a [`GraphDigest`] while the elements are read: one hash per
/// element is kept, never the element.
#[derive(Debug, Default)]
pub(crate) struct DigestBuilder {
    labels: BTreeMap<String, u64>,
    types: BTreeMap<String, u64>,
    node_hashes: Vec<u64>,
    edge_hashes: Vec<u64>,
}

impl DigestBuilder {
    /// Adds a node with `labels` and `props`; returns its content hash,
    /// which [`DigestBuilder::edge`] takes for its endpoints.
    pub(crate) fn node(&mut self, labels: &[String], props: &[(String, Value)]) -> u64 {
        let mut sorted: Vec<&String> = labels.iter().collect();
        sorted.sort();
        let mut line = vec![b'N'];
        line.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
        for l in sorted {
            put(&mut line, l);
            *self.labels.entry(l.clone()).or_default() += 1;
        }
        put_props(&mut line, props);
        let h = murmur3(&line);
        self.node_hashes.push(h);
        h
    }

    /// Adds an edge of type `ty` with `props` between the nodes of content
    /// hashes `start` and `end`.
    pub(crate) fn edge(&mut self, start: u64, end: u64, ty: &str, props: &[(String, Value)]) {
        let mut line = vec![b'E'];
        put(&mut line, ty);
        put_props(&mut line, props);
        line.extend_from_slice(&start.to_le_bytes());
        line.extend_from_slice(&end.to_le_bytes());
        *self.types.entry(ty.to_owned()).or_default() += 1;
        self.edge_hashes.push(murmur3(&line));
    }

    /// The digest: the node hashes sorted, then the edge hashes sorted,
    /// folded in that order.
    #[must_use]
    pub(crate) fn finish(mut self) -> GraphDigest {
        self.node_hashes.sort_unstable();
        self.edge_hashes.sort_unstable();
        let digest = self
            .node_hashes
            .iter()
            .chain(&self.edge_hashes)
            .fold(0u64, |d, h| fmix64(d.rotate_left(29) ^ h));
        GraphDigest {
            nodes: self.node_hashes.len() as u64,
            edges: self.edge_hashes.len() as u64,
            labels: self.labels,
            types: self.types,
            digest,
        }
    }
}

impl GraphDigest {
    /// The digest of `nodes` and `edges`. A node is its sorted labels and
    /// properties; an edge is its type, its properties and the hashes of
    /// its endpoints' content, so it does not depend on identifiers. The
    /// element hashes are sorted and folded in order ([`DigestBuilder`]).
    #[must_use]
    pub(crate) fn of(nodes: &[NodeContent], edges: &[EdgeContent]) -> GraphDigest {
        let mut b = DigestBuilder::default();
        let hashes: Vec<u64> = nodes.iter().map(|(ls, ps)| b.node(ls, ps)).collect();
        for (s, e, ty, props) in edges {
            b.edge(hashes[*s], hashes[*e], ty, props);
        }
        b.finish()
    }

    /// The digest of the graph at `graph` of `engine`, as a snapshot sees
    /// it, read element by element.
    ///
    /// # Panics
    ///
    /// If the graph cannot be read.
    #[must_use]
    pub(crate) fn of_graph(engine: &Engine, graph: &str) -> GraphDigest {
        let id = crate::ops::bulk::import::graph_at(engine, graph)
            .unwrap_or_else(|e| panic!("graph {graph}: {e}"))
            .0;
        let mut tx = engine.begin(Isolation::Snapshot).expect("begin a snapshot");
        let g = tx.graph(id).expect("the graph");
        let mut b = DigestBuilder::default();
        let mut hash_of = HashMap::new();
        each_node(engine, &mut tx, &g, &mut |n| {
            hash_of.insert(n.id, b.node(&n.labels, &n.props));
            Ok(())
        })
        .expect("read the nodes");
        each_edge(engine, &mut tx, &g, &mut |e| {
            b.edge(hash_of[&e.src], hash_of[&e.dst], &e.ty, &e.props);
            Ok(())
        })
        .expect("read the edges");
        tx.abort();
        b.finish()
    }
}

/// Runs `gql` on `s` and reads its result to the end.
///
/// # Panics
///
/// If it fails.
pub(crate) async fn run(s: &Session, gql: &str) {
    let mut st = s
        .execute(gql, Parameters::new())
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"));
    while st
        .next()
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"))
        .is_some()
    {}
}

/// The bytes allocated to the files under `dir` (`st_blocks`), its
/// subdirectories included; 0 if it does not exist.
#[must_use]
pub(crate) fn space_used(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => space_used(&e.path()),
            Ok(m) => m.blocks() * 512,
            Err(_) => 0,
        })
        .sum()
}

/// What [`check_equivalence`] found.
#[derive(Debug, Clone)]
pub(crate) struct Equivalence {
    /// The digest both paths gave.
    pub(crate) digest: GraphDigest,
    /// The parallel path's summary for each *K*.
    pub(crate) parallel: Vec<(usize, ParallelSummary)>,
    /// The largest space of the database directory, measured after each
    /// ingestion.
    pub(crate) peak_bytes: u64,
}

/// Loads `p` into `db` by the bulk path into `/public/lpg`, then by the
/// parallel path with each *K* of `ks` and `opts` into its own new graph
/// `/public/k<K>`, and checks that every graph has the bulk graph's
/// digest (TS-30 Datasets, Equivalence oracle), and that each of the *K*
/// edge sessions created an edge when there are at least *K* edges. The import reports go to
/// `reports`. The database directory's space is measured after each
/// ingestion. `what` names the dataset in the failure messages.
///
/// # Panics
///
/// If an import fails or a digest differs; the message names *K*.
pub(crate) async fn check_equivalence(
    db: &Database,
    p: &Prepared,
    ks: &[usize],
    opts: &ParallelOptions,
    reports: &Path,
    what: &str,
) -> Equivalence {
    let engine = db.engine_handle();
    let location = engine.core().location.clone();
    let s = db.session(OWNER, None, None).await.expect("a session");
    let bulk = ingest_bulk(&s, p, "/public/lpg", reports)
        .await
        .unwrap_or_else(|e| panic!("{what}: the bulk path: {e}"));
    eprintln!("NOTE: {what}: bulk path loaded");
    let digest = GraphDigest::of_graph(&engine, "/public/lpg");
    eprintln!("NOTE: {what}: bulk graph digested");
    assert_eq!(
        (bulk.nodes, bulk.edges, bulk.invalid),
        (digest.nodes, digest.edges, 0),
        "{what}: the bulk path's summary"
    );
    let mut peak = space_used(&location);
    let mut parallel = Vec::new();
    for &k in ks {
        let graph = format!("/public/k{k}");
        run(&s, &format!("CREATE GRAPH {graph} ANY")).await;
        let sum = ingest_parallel(db, p, k, &graph, reports, opts)
            .await
            .unwrap_or_else(|e| panic!("{what}: the parallel path with K = {k}: {e}"));
        let got = GraphDigest::of_graph(&engine, &graph);
        assert_eq!(
            got, digest,
            "{what}: the parallel path with K = {k} ({sum:?}) differs from the bulk path"
        );
        assert_eq!(
            (sum.nodes, sum.edges),
            (digest.nodes, digest.edges),
            "{what}: the parallel path's summary with K = {k}"
        );
        if digest.edges >= k as u64 {
            assert!(
                sum.session_edges.iter().all(|&n| n > 0),
                "{what}: with K = {k} an edge session created no edge: {:?}",
                sum.session_edges
            );
        }
        peak = peak.max(space_used(&location));
        parallel.push((k, sum));
    }
    drop(engine);
    drop(s);
    Equivalence {
        digest,
        parallel,
        peak_bytes: peak,
    }
}

impl TestContext {
    /// A new database for a dataset run of `tier`: under `temp_dir()` for
    /// the `quick` tier, under `persistent_dir()` for `full` and `monster`
    /// (TS-30 Datasets, Runs), on a storage without `FaultStorage`
    /// ([`TestContext::new_unfaulted_database_in`], rmp #109 DECISION
    /// 1211).
    pub(crate) async fn new_dataset_database(&mut self, tier: Tier) -> Database {
        self.new_unfaulted_database_in(tier != Tier::Quick).await
    }

    /// The run's directory of a dataset run of `tier`, where
    /// [`TestContext::new_dataset_database`] puts its database:
    /// `temp_dir()` for the `quick` tier, `persistent_dir()` for `full` and
    /// `monster`. The run's other files (the import reports) go under it,
    /// so that they are removed with it (rmp #109 DECISION 1248).
    pub(crate) fn dataset_dir(&mut self, tier: Tier) -> &Path {
        if tier == Tier::Quick {
            self.temp_dir()
        } else {
            self.persistent_dir()
        }
    }
}

//! Ingestion of a prepared dataset and the equivalence oracle (TS-30
//! Datasets: Bulk path, Parallel path, Equivalence oracle).
//!
//! - **Bulk** ([`ingest_bulk`]): one [`ImportRequest`] with
//!   [`ImportMode::FastLoad`] into an empty graph (TS-26 steps 1 to 7).
//! - **Parallel** ([`ingest_parallel`]): *K* sessions import the parts of
//!   [`Prepared::partitions`] at once, each by one
//!   [`ImportMode::Transactional`] request, and import a part again after
//!   a serialization failure (25N11) or a deadlock (50N05), the two
//!   errors that abort a transaction for its concurrency alone (TS-15).
//!   The importer reads a request's node files before its edge files, so
//!   each edge's nodes exist when it is read.
//! - **Oracle** ([`GraphDigest`]): node and edge counts, per label and per
//!   type, and a digest of every element's content in sorted order, which
//!   does not depend on element identifiers. Lucene compares two indexes
//!   element by element the same way (`LuceneTestCase.assertReaderEquals`
//!   @ `3d903e3`, Apache-2.0).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use super::super::random::{fmix64, murmur3};
use super::super::{OWNER, TestContext};
use super::catalogue::Tier;
use super::prepare::{CsvSet, Prepared, TableKind};
use crate::error::Error;
use crate::ops::bulk::export::{each_edge, each_node};
use crate::ops::bulk::{ImportMode, ImportRequest, ImportSummary, InputFile};
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::types::Value;
use crate::types::lexical::{NoContents, annotated};
use crate::{Database, Parameters, Session};

/// How many times a part is imported again after a concurrency abort
/// before the parallel path fails: far above what *K* ≤ 8 sessions need,
/// so only a livelock reaches it.
pub(crate) const MAX_RETRIES: u32 = 100;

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
    /// The parts imported, at most *K*.
    pub(crate) parts: usize,
    pub(crate) nodes: u64,
    pub(crate) edges: u64,
    /// Imports run again after a concurrency abort.
    pub(crate) retries: u64,
}

/// Whether `e` aborted a transaction for its concurrency alone (TS-15): a
/// serialization failure or a deadlock.
fn concurrency_abort(e: &Error) -> bool {
    matches!(e.code(), "25N11" | "50N05")
}

/// Imports the parts `parts` of `p` into the graph at `graph` of `db`,
/// each by its own session and one transactional request, all at once
/// (TS-30 Datasets, Parallel path).
///
/// # Errors
///
/// The first import error other than a concurrency abort, or a part that
/// still aborts after [`MAX_RETRIES`] tries.
pub(crate) async fn ingest_parallel(
    db: &Database,
    p: &Prepared,
    parts: &[CsvSet],
    graph: &str,
    reports: &Path,
) -> Result<ParallelSummary, Error> {
    let mut set = tokio::task::JoinSet::new();
    for (i, part) in parts.iter().enumerate() {
        let s = db.session(OWNER, None, None).await?;
        let (p, part, graph) = (p.clone(), part.clone(), graph.to_owned());
        let reports = reports.to_path_buf();
        set.spawn(async move {
            let mut retries = 0u64;
            for attempt in 0..=MAX_RETRIES {
                let report = format!("parallel-{}-p{i}-a{attempt}.jsonl", graph.replace('/', "_"));
                let req = request(
                    &p,
                    &part,
                    &graph,
                    ImportMode::Transactional,
                    &reports,
                    &report,
                );
                match s.import(req).await {
                    Ok(sum) => return Ok((sum, retries)),
                    Err(e) if concurrency_abort(&e) && attempt < MAX_RETRIES => retries += 1,
                    Err(e) => return Err(e),
                }
            }
            unreachable!("the last attempt returns")
        });
    }
    let mut out = ParallelSummary {
        parts: parts.len(),
        ..ParallelSummary::default()
    };
    let mut first_error = None;
    while let Some(joined) = set.join_next().await {
        match joined.expect("an import task does not panic") {
            Ok((sum, retries)) => {
                out.nodes += sum.nodes;
                out.edges += sum.edges;
                out.retries += retries;
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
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

impl GraphDigest {
    /// The digest of `nodes` and `edges`. A node is its sorted labels and
    /// properties; an edge is its type, its properties and the hashes of
    /// its endpoints' content, so it does not depend on identifiers. The
    /// element lines are sorted and folded in order.
    #[must_use]
    pub(crate) fn of(nodes: &[NodeContent], edges: &[EdgeContent]) -> GraphDigest {
        let mut labels = BTreeMap::new();
        let mut node_lines: Vec<Vec<u8>> = Vec::with_capacity(nodes.len());
        for (ls, props) in nodes {
            let mut sorted = ls.clone();
            sorted.sort();
            let mut line = vec![b'N'];
            line.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
            for l in &sorted {
                put(&mut line, l);
                *labels.entry(l.clone()).or_default() += 1;
            }
            put_props(&mut line, props);
            node_lines.push(line);
        }
        let hashes: Vec<u64> = node_lines.iter().map(|l| murmur3(l)).collect();
        let mut types = BTreeMap::new();
        let mut edge_lines: Vec<Vec<u8>> = Vec::with_capacity(edges.len());
        for (s, e, ty, props) in edges {
            let mut line = vec![b'E'];
            put(&mut line, ty);
            put_props(&mut line, props);
            line.extend_from_slice(&hashes[*s].to_le_bytes());
            line.extend_from_slice(&hashes[*e].to_le_bytes());
            *types.entry(ty.clone()).or_default() += 1;
            edge_lines.push(line);
        }
        node_lines.sort_unstable();
        edge_lines.sort_unstable();
        let digest = node_lines
            .iter()
            .chain(&edge_lines)
            .fold(0u64, |d, l| fmix64(d.rotate_left(29) ^ murmur3(l)));
        GraphDigest {
            nodes: nodes.len() as u64,
            edges: edges.len() as u64,
            labels,
            types,
            digest,
        }
    }

    /// The digest of the graph at `graph` of `engine`, as a snapshot sees
    /// it.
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
        let mut nodes = Vec::new();
        let mut index = HashMap::new();
        each_node(engine, &mut tx, &g, &mut |n| {
            index.insert(n.id, nodes.len());
            nodes.push((n.labels, n.props));
            Ok(())
        })
        .expect("read the nodes");
        let mut edges = Vec::new();
        each_edge(engine, &mut tx, &g, &mut |e| {
            edges.push((index[&e.src], index[&e.dst], e.ty, e.props));
            Ok(())
        })
        .expect("read the edges");
        tx.abort();
        GraphDigest::of(&nodes, &edges)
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
/// parallel path with each *K* of `ks` into its own new graph
/// `/public/k<K>`, and checks that every graph has the bulk graph's
/// digest (TS-30 Datasets, Equivalence oracle). The import reports go to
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
    reports: &Path,
    what: &str,
) -> Equivalence {
    let engine = db.engine_handle();
    let location = engine.core().location.clone();
    let s = db.session(OWNER, None, None).await.expect("a session");
    let bulk = ingest_bulk(&s, p, "/public/lpg", reports)
        .await
        .unwrap_or_else(|e| panic!("{what}: the bulk path: {e}"));
    let digest = GraphDigest::of_graph(&engine, "/public/lpg");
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
        let parts = p
            .partitions(k)
            .unwrap_or_else(|e| panic!("{what}: partitions for K = {k}: {e}"));
        let sum = ingest_parallel(db, p, &parts, &graph, reports)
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
    /// (TS-30 Datasets, Runs).
    pub(crate) async fn new_dataset_database(&mut self, tier: Tier) -> Database {
        self.new_database_in(tier != Tier::Quick).await
    }
}

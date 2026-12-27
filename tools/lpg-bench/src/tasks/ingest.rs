//! Ingestion tasks and the graph digest (TS-30 Tasks: Ingestion; rmp
//! #119), after Lucene's `AddDocTask` and `UpdateDocTask`
//! (`lucene/benchmark/.../byTask/tasks/` @ `3d903e3`, Apache-2.0) and
//! sprint 9's two load paths (lpg `src/test_support/datasets/ingest.rs`,
//! rmp #108; lpg's own code, MIT).
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `BulkImport([threads=N])` | one `ImportMode::FastLoad` request of the whole source on `N` worker threads (lpg's default without it: the smaller of 8 and the available threads, `DEFAULT_WORKERS` in lpg's `src/ops/bulk/mod.rs`); the count is recorded as the figure `threads` | nodes + edges imported |
//! | `TxImport(K[, batch=B][, node_batch=N])` | *K* sessions import disjoint node parts by `ImportMode::Transactional` requests, then create the edges by GQL batches of *B* edges | nodes + edges written |
//! | `AddNodes` | the nodes of the next `ElementMaker` batch, `INSERT` in transactions of `tx.size` | nodes created |
//! | `AddEdges` | the edges of the next batch, `MATCH … INSERT` | edges created |
//! | `UpdateProps([prop=u][, type=int][, len=8][, key=id])` | `SET n.<prop>` on the nodes of the next batch, to a value of `type` ([`super::values`]: every property value type lpg stores, `list_<type>` a list of `len` items) | properties set |
//! | `GqlWrite(gql=<statement>)`, `GqlWrite(category=C[, file=F])` | one GQL write statement, written inline (everything after `gql=`, which comes last) or category `C` of the task file `F` (default `tasks.file`), auto-commit | elements written: the sum of lpg's summary counters (nodes and edges created and deleted, properties set, labels added and removed) |
//! | `SetLabel(label=L[, key=id])`, `RemoveLabel(label=L[, key=id])` | `SET n:L`, `REMOVE n:L` (GD02) | labels added or removed |
//! | `DeleteElements([detach=true][, key=id])` | `[DETACH \| NODETACH] DELETE` of the nodes, or `DELETE` of the edges, of the next batch (GD04) | nodes + edges deleted |
//! | `GraphDigest` | lpg's JSON Lines export of the graph into a sink that discards its bytes (measured); the sprint 9 graph digest of a second export after the window, recorded as a result check (rmp #287) | 1 |
//!
//! **Parallel path.** lpg's importer connects an edge only to nodes of
//! its own request (FR-IMP-005), so edges cannot be split across import
//! requests (sprint 9 FINDING 1132). `TxImport` therefore follows sprint
//! 9's parallel path (rmp #108 DECISION 1170): node parts by concurrent
//! transactional imports, then the edges by concurrent serializable
//! transactions of one `FOR r IN $rows MATCH (a {key: r.s}), (b {key:
//! r.e}) INSERT (a)-[:T {…}]->(b)` statement per edge shape (rmp #172).
//! A part or a batch aborted for its concurrency alone (25N11, 50N05) is
//! run again after a jittered exponential delay (Neo4j Java driver
//! `ExponentialBackoffRetryLogic`, as sprint 9 ports it). It creates no
//! index: an endpoint `MATCH` without an index on the key is a label
//! scan, so an algorithm file creates the key index first
//! (`CreateIndex`), which keeps load, index and check apart (TS-30 Phase
//! split). The edge rows are read from the source inside the measured
//! interval, as the importer reads its files inside `BulkImport`'s.
//!
//! **`UpdateProps` values** are drawn from the static seed, the property,
//! the round and the node's key ([`PerfRunData::static_seed`]), so that a
//! read after the update gives the same result in every process of a
//! comparison (TS-30 Seeds).
//!
//! **`GqlWrite`** runs a statement the ingestion feeds cannot express (a
//! property computed from the graph, a write-mode preparation): its rows'
//! checksum and its summary counters are recorded as the result check
//! `GqlWrite | <statement> | data v<n>`, `n` the data version before it;
//! `expected=` (before `gql=`) is a record count or a checksum that fails
//! the run on a mismatch, as the queries' `expected` does.
//!
//! **Write tasks** draw kind-pure batches (`ElementMaker::next_batch_of`):
//! a node task meeting the source's edges ends `: *` (no more nodes); an
//! edge task meeting nodes fails, since their nodes are not written yet.
//! Nodes are matched by their labels and the property `key` (default
//! `id`, the synthetic source's key).
//!
//! **Digest.** After `BulkImport` and `TxImport`, and in `GraphDigest`,
//! the graph is exported in JSON Lines into the digest sink, its sprint 9
//! digest computed as lpg writes it ([`crate::digest`]) and recorded as
//! the result check `graph digest after loading <graph.source>` (or `… at
//! line L round R` for `GraphDigest`), so that every load of one source,
//! and both competitors, must give the same graph. The export after a load
//! runs in the unmeasured `tear_down`. `GraphDigest` measures lpg's export
//! alone, into a sink that discards its bytes, and digests a second export
//! in its unmeasured `tear_down` (rmp #287): the digest's parsing and
//! hashing ran inside the window before, about 35 % of the row's CPU (rmp
//! #283 FINDING N5).
//!
//! **Inputs.** CSV files the importer reads (the synthetic source written
//! out, the parts of `TxImport`) and the export of the digest go to
//! `<LPG_BENCH_WORK_DIR>.inputs`, a sibling on the same file system, so
//! that the space figure of a task is the database's alone; it is deleted
//! when the run ends.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lpg::{Parameters, Value};
use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::{GRAPH, OWNER, concurrency_abort, database, fatal, lease, lpg_err, split_params};
use crate::digest::GraphDigest;
use crate::feeds::element_maker::{EdgeRec, ElementMaker, NodeRec};
use crate::feeds::graph_source::TableKind;
use crate::feeds::synthetic::{EDGE_PROP, NODE_PROPS};
use crate::run::PerfRunData;
use crate::task::{CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// How many times a part or a batch is run again after a concurrency abort
/// before the task fails (sprint 9 `MAX_RETRIES`).
pub const MAX_RETRIES: u32 = 100;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// The inputs directory of the run, created when missing.
///
/// # Errors
///
/// No work directory, or it cannot be created (fatal).
pub fn inputs_dir(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let w = run
        .work_dir()
        .ok_or_else(|| fatal("the ingestion tasks need LPG_BENCH_WORK_DIR"))?;
    let mut name = w
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".inputs");
    let d = w.with_file_name(name);
    std::fs::create_dir_all(&d).map_err(|e| fatal(format!("create {}: {e}", d.display())))?;
    Ok(d)
}

/// Deletes the inputs directory (end of the run).
pub fn cleanup(run: &PerfRunData) {
    if let Some(w) = run.work_dir() {
        let mut name = w
            .file_name()
            .map(std::ffi::OsStr::to_os_string)
            .unwrap_or_default();
        name.push(".inputs");
        let d = w.with_file_name(name);
        if d.exists()
            && let Err(e) = std::fs::remove_dir_all(&d)
        {
            run.log(&format!("WARNING: delete {}: {e}", d.display()));
        }
    }
}

/// A unique file or directory name with `prefix`.
fn unique(prefix: &str, ext: &str) -> String {
    format!(
        "{prefix}-{}-{}{ext}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// One node file of a source to import.
#[derive(Debug, Clone)]
struct NodeFile {
    file: String,
    labels: Vec<String>,
}

/// The CSV files of a source.
#[derive(Debug, Clone)]
struct CsvSource {
    name: String,
    dir: PathBuf,
    integer_ids: bool,
    nodes: Vec<NodeFile>,
    edges: Vec<(String, Option<String>)>,
}

/// Writes the synthetic source as two CSV files, once per run: `nodes.csv`
/// (`id:ID(N)`, label `N`) and `edges.csv` (`:START_ID(N)`, `:END_ID(N)`,
/// `:TYPE`), with the typed columns of `synthetic.props`, the elements `ElementMaker` gives, in its order and with its
/// seed.
fn synthetic_csv(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let ext = run.ext();
    let mut cached = ext.synthetic_csv();
    // One directory per synthetic shape and static seed: the
    // `synthetic.*` properties may change by round, and the graph is
    // drawn from the static seed.
    let dir = inputs_dir(run)?.join(format!(
        "synthetic-{:016x}",
        crate::seeds::murmur3(
            format!("{} static {:X}", synthetic_name(run), run.static_seed()?).as_bytes()
        )
    ));
    if let Some(d) = cached.as_ref()
        && *d == dir
        && d.is_dir()
    {
        return Ok(d.clone());
    }
    if let Some(old) = cached.take() {
        let _ = std::fs::remove_dir_all(old);
    }
    std::fs::create_dir_all(&dir).map_err(|e| fatal(format!("create {}: {e}", dir.display())))?;
    let io = |e: std::io::Error| fatal(format!("write {}: {e}", dir.display()));
    let csv_err = |e: csv::Error| fatal(format!("write {}: {e}", dir.display()));
    let mut nodes = csv::Writer::from_path(dir.join("nodes.csv")).map_err(csv_err)?;
    let mut edges = csv::Writer::from_path(dir.join("edges.csv")).map_err(csv_err)?;
    let typed: bool = crate::feeds::prop(run, "synthetic.props", false)?;
    let mut node_head = vec!["id:ID(N)".to_owned()];
    let mut edge_head = [":START_ID(N)", ":END_ID(N)", ":TYPE"]
        .map(str::to_owned)
        .to_vec();
    if typed {
        node_head.extend(NODE_PROPS.iter().map(|(n, t)| format!("{n}:{t}")));
        edge_head.push(format!("{}:{}", EDGE_PROP.0, EDGE_PROP.1));
    }
    nodes.write_record(&node_head).map_err(csv_err)?;
    edges.write_record(&edge_head).map_err(csv_err)?;
    let mut maker = ElementMaker::with_batch(run, 4096)?;
    loop {
        let b = match maker.next_batch() {
            Ok(b) => b,
            Err(TaskError::NoMoreData) => break,
            Err(e) => return Err(e),
        };
        if maker.iterations > 0 {
            break;
        }
        for n in &b.nodes {
            // An absent property is an empty field.
            let field = |name: &str| {
                n.props
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| value_text(v))
                    .unwrap_or_default()
            };
            let mut record = vec![field("id")];
            if typed {
                record.extend(NODE_PROPS.iter().map(|(name, _)| field(name)));
            }
            nodes.write_record(&record).map_err(csv_err)?;
        }
        for e in &b.edges {
            let mut record = vec![
                value_text(&e.start.value),
                value_text(&e.end.value),
                e.ty.clone(),
            ];
            record.extend(e.props.iter().map(|(_, v)| value_text(v)));
            edges.write_record(&record).map_err(csv_err)?;
        }
    }
    nodes.flush().map_err(io)?;
    edges.flush().map_err(io)?;
    *cached = Some(dir.clone());
    Ok(dir)
}

/// The synthetic source with its shape: the name its load digest is
/// checked under, so that rounds of different sizes are not compared.
fn synthetic_name(run: &PerfRunData) -> String {
    let cfg = run.config();
    let g = |k: &str| cfg.get_str(k).unwrap_or("-").to_owned();
    // The name of a source without properties is what it was before
    // `synthetic.props` existed, so that its recorded digests stay
    // comparable (rmp #598).
    let props = match cfg.get("synthetic.props", false) {
        Ok(true) => " props",
        _ => "",
    };
    format!(
        "synthetic nodes={} edges={} types={} skew={}{props}",
        g("synthetic.nodes"),
        g("synthetic.edges"),
        g("synthetic.types"),
        g("synthetic.skew")
    )
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Int(i) => i.to_string(),
        Value::Float(x) => x.to_string(),
        Value::Date(d) => d.to_string(),
        Value::String(s) => s.to_string(),
        other => format!("{other:?}"),
    }
}

/// The CSV files of `graph.source`.
fn csv_source(run: &PerfRunData) -> Result<CsvSource, TaskError> {
    let spec = crate::feeds::scaled_source(run)?;
    if spec == "synthetic" {
        let dir = synthetic_csv(run)?;
        return Ok(CsvSource {
            name: synthetic_name(run),
            dir,
            integer_ids: true,
            nodes: vec![NodeFile {
                file: "nodes.csv".into(),
                labels: vec!["N".into()],
            }],
            edges: vec![("edges.csv".into(), None)],
        });
    }
    let src = crate::feeds::subgraph::resolve(run, &spec)?;
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for t in src.tables.iter().filter(|t| t.rows > 0) {
        match &t.kind {
            TableKind::Nodes(l) => nodes.push(NodeFile {
                file: t.file.clone(),
                labels: l.clone(),
            }),
            TableKind::Edges(ty) => edges.push((t.file.clone(), Some(ty.clone()))),
        }
    }
    Ok(CsvSource {
        // A subgraph's name holds its resolved size.
        name: if crate::feeds::subgraph::is_subgraph(&spec) {
            src.name.clone()
        } else {
            spec
        },
        dir: src.dir,
        integer_ids: src.integer_ids,
        nodes,
        edges,
    })
}

/// The import request of `nodes` and `edges` of `src` (files relative to
/// `dir`), its report a new file in the inputs directory.
fn request(
    run: &PerfRunData,
    src: &CsvSource,
    dir: &Path,
    nodes: &[NodeFile],
    edges: &[(String, Option<String>)],
    mode: lpg::ImportMode,
) -> Result<lpg::ImportRequest, TaskError> {
    let reports = reports_dir(run)?;
    Ok(request_in(src, dir, nodes, edges, mode, &reports))
}

/// The directory of the import report files, created when missing.
fn reports_dir(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let reports = inputs_dir(run)?.join("reports");
    std::fs::create_dir_all(&reports)
        .map_err(|x| fatal(format!("create {}: {x}", reports.display())))?;
    Ok(reports)
}

/// [`request`] with the report in `reports`, which exists.
fn request_in(
    src: &CsvSource,
    dir: &Path,
    nodes: &[NodeFile],
    edges: &[(String, Option<String>)],
    mode: lpg::ImportMode,
    reports: &Path,
) -> lpg::ImportRequest {
    let n = nodes
        .iter()
        .map(|f| {
            let mut i = lpg::InputFile::new(&f.file);
            i.labels.clone_from(&f.labels);
            i
        })
        .collect();
    let e = edges
        .iter()
        .map(|(f, ty)| {
            let mut i = lpg::InputFile::new(f);
            i.edge_type.clone_from(ty);
            i
        })
        .collect();
    let mut r = lpg::ImportRequest::csv(GRAPH, dir, n, e, &unique("import", ".jsonl"));
    r.mode = mode;
    r.id_type = if src.integer_ids {
        lpg::IdType::Integer
    } else {
        lpg::IdType::String
    };
    r.report_location = reports.to_path_buf();
    r
}

/// The sprint 9 digest of the run's graph now (module documentation).
///
/// # Errors
///
/// No open database (fatal), the export's error, or an export the digest
/// cannot read (fatal: the check cannot be made).
pub fn graph_digest(run: &PerfRunData) -> Result<GraphDigest, TaskError> {
    // rmp #268: the export is digested as lpg writes it, through the
    // database's `SinkStorage`; the location is never created.
    let dir = inputs_dir(run)?.join(unique("digest", ""));
    let sink = crate::digest::ExportSink::register(&dir, "graph.jsonl");
    export_graph(run, &dir)?;
    sink.finish().map_err(fatal)
}

/// A location registered for one JSON Lines export of the run's graph
/// whose bytes are discarded (rmp #287): no file, no digest. Registering
/// it is framework work, done before the export's window (rmp #297);
/// dropping it unregisters the location.
pub struct DiscardingExport {
    dir: PathBuf,
    sink: crate::digest::ExportSink,
}

impl DiscardingExport {
    /// Registers a new location for an export of the run's graph.
    ///
    /// # Errors
    ///
    /// The run's inputs directory cannot be named (fatal).
    pub fn register(run: &PerfRunData) -> Result<DiscardingExport, TaskError> {
        let dir = inputs_dir(run)?.join(unique("export", ""));
        let sink = crate::digest::ExportSink::register_discarding(&dir, "graph.jsonl");
        Ok(DiscardingExport { dir, sink })
    }

    /// lpg's export of the run's graph into the location: the bytes lpg
    /// wrote.
    ///
    /// # Errors
    ///
    /// No open database (fatal), the export's error, or a second export
    /// into the location (the sink refuses a second file).
    pub fn export(&self, run: &PerfRunData) -> Result<u64, TaskError> {
        export_graph(run, &self.dir)?;
        self.sink.discarded().map_err(fatal)
    }
}

/// Exports the run's graph in JSON Lines to `graph.jsonl` in `dir`.
fn export_graph(run: &PerfRunData, dir: &Path) -> Result<(), TaskError> {
    let db = database(run)?;
    run.block_on(async {
        let s = db.session(OWNER, None, None).await?;
        s.export(
            lpg::ExportScope::Graph(GRAPH.to_owned()),
            lpg::Format::JsonLines,
            dir,
            &["graph.jsonl"],
        )
        .await
    })
    .map(|_| ())
    .map_err(|e| lpg_err("export the graph for its digest", &e))
}

/// Records the digest after a load of `source` as a result check.
fn check_load(ctx: &mut TaskCtx<'_>, source: &str) -> Result<(), TaskError> {
    let t0 = crate::probes::mono_ns();
    let d = graph_digest(ctx.run)?;
    #[allow(clippy::cast_precision_loss)]
    let secs = (crate::probes::mono_ns() - t0) as f64 / 1e9;
    let text = d.text();
    ctx.run.log(&format!(
        "graph digest after loading {source} ({secs:.3} s, unmeasured): {text}"
    ));
    ctx.check(&format!("graph digest after loading {source}"), &text)
}

#[derive(Clone)]
struct BulkImport {
    /// `threads=N`: the request's worker count; `None` keeps lpg's
    /// default (rmp #217).
    threads: Option<std::num::NonZeroUsize>,
    req: Option<lpg::ImportRequest>,
    session: Option<lpg::Session>,
    source: String,
    /// Whether the last `do_logic` loaded the source completely: only
    /// then is the graph digest a load result to check (rmp #119 FINDING).
    loaded: bool,
}

impl PerfTask for BulkImport {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let src = csv_source(ctx.run)?;
        let dir = src.dir.clone();
        let mut req = request(
            ctx.run,
            &src,
            &dir,
            &src.nodes,
            &src.edges,
            lpg::ImportMode::FastLoad,
        )?;
        if let Some(t) = self.threads {
            req.workers = t;
        }
        self.req = Some(req);
        self.source = src.name;
        let db = database(ctx.run)?;
        self.session = Some(
            ctx.run
                .block_on(db.session(OWNER, None, None))
                .map_err(|e| lpg_err("open a session", &e))?,
        );
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (Some(req), Some(s)) = (self.req.take(), self.session.as_ref()) else {
            return Err(fatal("setup did not run"));
        };
        #[allow(clippy::cast_precision_loss)]
        crate::ext::record(ctx, "threads", req.workers.get() as f64);
        let sum = ctx
            .run
            .block_on(s.import(req))
            .map_err(|e| lpg_err("BulkImport", &e))?;
        ctx.run.ext().bump_data();
        self.loaded = true;
        ctx.run
            .ext()
            .push_size(ctx.run.config().round(), sum.nodes + sum.edges);
        Ok(sum.nodes + sum.edges)
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.session = None;
        // A failed, refused or timed-out load is recorded as such; the
        // digest of its partial graph is not a result to compare.
        ctx.run.ext().record_load(&self.source, self.loaded);
        if std::mem::take(&mut self.loaded) && ctx.run.database().is_some() {
            check_load(ctx, &self.source.clone())?;
        }
        Ok(())
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(BulkImport {
            threads: self.threads,
            req: None,
            session: None,
            source: String::new(),
            loaded: false,
        })
    }
}

/// Splits the rows of every node file of `src` into `k` contiguous parts,
/// written under `dir/part-<i>/` with the file's header (records copied
/// field by field, so quoted fields stay whole). Returns, per part, its
/// directory and node files.
fn node_parts(
    src: &CsvSource,
    k: usize,
    dir: &Path,
) -> Result<Vec<(PathBuf, Vec<NodeFile>)>, String> {
    let mut parts: Vec<(PathBuf, Vec<NodeFile>)> = (0..k)
        .map(|i| (dir.join(format!("part-{i}")), Vec::new()))
        .collect();
    for (p, _) in &parts {
        std::fs::create_dir_all(p).map_err(|e| format!("create {}: {e}", p.display()))?;
    }
    for (fi, f) in src.nodes.iter().enumerate() {
        let path = src.dir.join(&f.file);
        let count = {
            let mut r =
                csv::Reader::from_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut n = 0u64;
            let mut rec = csv::StringRecord::new();
            while r
                .read_record(&mut rec)
                .map_err(|e| format!("{}: {e}", path.display()))?
            {
                n += 1;
            }
            n
        };
        let mut r =
            csv::Reader::from_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let header = r
            .headers()
            .map_err(|e| format!("{}: {e}", path.display()))?
            .clone();
        let mut rec = csv::StringRecord::new();
        let name = format!("n{fi}.csv");
        for (i, (pdir, files)) in parts.iter_mut().enumerate() {
            let (lo, hi) = (
                count * i as u64 / k as u64,
                count * (i as u64 + 1) / k as u64,
            );
            let out = pdir.join(&name);
            let mut w =
                csv::Writer::from_path(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            w.write_record(&header)
                .map_err(|e| format!("{}: {e}", out.display()))?;
            for _ in lo..hi {
                if !r
                    .read_record(&mut rec)
                    .map_err(|e| format!("{}: {e}", path.display()))?
                {
                    break;
                }
                w.write_record(&rec)
                    .map_err(|e| format!("{}: {e}", out.display()))?;
            }
            w.flush().map_err(|e| format!("{}: {e}", out.display()))?;
            if hi > lo {
                files.push(NodeFile {
                    file: name.clone(),
                    labels: f.labels.clone(),
                });
            }
        }
    }
    Ok(parts)
}

/// The delay before retry `n` of an aborted part or batch: 2 ms doubled
/// per retry, at most 1 s, ± 20 % drawn from `rng` (sprint 9
/// `retry_delay`, after the Neo4j Java driver's
/// `ExponentialBackoffRetryLogic.java:48-50, 130-134, 300-309` @ `3b3fcfa`,
/// Apache-2.0).
#[must_use]
pub fn retry_delay(n: u32, rng: &mut ChaCha8Rng) -> std::time::Duration {
    let max: u64 = 1_000_000;
    let base = 2_000u64.saturating_mul(1u64 << n.min(32)).min(max);
    let jitter = base / 5;
    std::time::Duration::from_micros(rng.random_range(base - jitter..=base + jitter))
}

/// What [`retrying`] did besides the attempt's value: the retries and the
/// time slept in the back-off before them.
#[derive(Debug, Clone, Copy, Default)]
struct Retried {
    retries: u64,
    /// The back-off sleeps' measured time, ns (`CLOCK_MONOTONIC` around
    /// each sleep: the time asked for and the scheduler's lateness).
    slept_ns: u64,
}

impl Retried {
    fn add(&mut self, o: Retried) {
        self.retries += o.retries;
        self.slept_ns += o.slept_ns;
    }
}

/// Records the retries and their back-off sleep of a run (rmp #325): the
/// sleep is lpg-bench's retry policy, inside the measured window, shown
/// beside the elapsed time and never subtracted from it.
fn record_retries(ctx: &TaskCtx<'_>, r: Retried) {
    #[allow(clippy::cast_precision_loss)]
    {
        crate::ext::record(ctx, "retries", r.retries as f64);
        crate::ext::record(ctx, RETRY_SLEEP_MS, r.slept_ns as f64 / 1e6);
    }
}

/// The task figure of the retries' back-off sleep, ms per run (rmp #325).
pub const RETRY_SLEEP_MS: &str = "retry_sleep_ms";

/// Runs `attempt` until it succeeds, again after each concurrency abort,
/// at most [`MAX_RETRIES`] times more; returns its value, the retries and
/// the time slept before them (rmp #325).
fn retrying<T>(
    rng: &mut ChaCha8Rng,
    mut attempt: impl FnMut() -> Result<T, lpg::Error>,
) -> Result<(T, Retried), lpg::Error> {
    let mut r = Retried::default();
    for n in 0..=MAX_RETRIES {
        match attempt() {
            Ok(v) => return Ok((v, r)),
            Err(e) if concurrency_abort(&e) && n < MAX_RETRIES => {
                let d = retry_delay(n, rng);
                let t0 = crate::probes::mono_ns();
                std::thread::sleep(d);
                r.slept_ns += crate::probes::mono_ns().saturating_sub(t0);
                r.retries += 1;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the last attempt returns")
}

/// lpg's `quote` of sprint 9 (`src/test_support/gen/names.rs`): a GQL name
/// between backticks, `` ` `` doubled and `\` escaped.
#[must_use]
pub fn quote(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('`');
    for c in name.chars() {
        match c {
            '`' => out.push_str("``"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('`');
    out
}

/// The label that every node of each ID space has, when one exists:
/// the edge statements match an endpoint by it and its key.
fn space_labels(run: &PerfRunData) -> Result<BTreeMap<String, Option<String>>, TaskError> {
    let spec = crate::feeds::scaled_source(run)?;
    if spec == "synthetic" {
        return Ok(BTreeMap::from([("N".to_owned(), Some("N".to_owned()))]));
    }
    let src = crate::feeds::subgraph::resolve(run, &spec)?;
    let mut by_space: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    for t in &src.tables {
        let TableKind::Nodes(labels) = &t.kind else {
            continue;
        };
        for f in &t.header {
            let Some(i) = f.find(":ID") else { continue };
            let rest = &f[i + 3..];
            let space = rest
                .strip_prefix('(')
                .and_then(|r| r.strip_suffix(')'))
                .unwrap_or("")
                .to_owned();
            let e = by_space
                .entry(space)
                .or_insert_with(|| Some(labels.clone()));
            if let Some(common) = e {
                common.retain(|l| labels.contains(l));
            }
        }
    }
    Ok(by_space
        .into_iter()
        .map(|(s, l)| (s, l.and_then(|v| v.into_iter().next())))
        .collect())
}

fn node_pattern(var: &str, label: Option<&String>, key: &str, value: &str) -> String {
    match label {
        Some(l) => format!("({var}:{} {{{}: {value}}})", quote(l), quote(key)),
        None => format!("({var} {{{}: {value}}})", quote(key)),
    }
}

/// The statements that create `edges`: one `FOR … MATCH … INSERT` per
/// edge shape (endpoint spaces and keys, type, property keys), in order of
/// each shape's first edge, the shape's edges as records `{s, e, p0, …}`
/// (sprint 9 `for_statements`, rmp #172).
#[must_use]
pub fn edge_statements(
    edges: &[EdgeRec],
    labels: &BTreeMap<String, Option<String>>,
) -> Vec<(String, Parameters)> {
    edge_statements_as(edges, labels, false)
}

/// [`edge_statements`] that delete instead: `FOR r IN $rows MATCH (a {key:
/// r.s}), (b {key: r.e}) MATCH (a)-[x:T]->(b) DELETE x`. An edge is found
/// by its endpoints and type only: every edge of that type between them
/// is deleted, since the source does not tell parallel edges apart.
#[must_use]
pub fn edge_delete_statements(
    edges: &[EdgeRec],
    labels: &BTreeMap<String, Option<String>>,
) -> Vec<(String, Parameters)> {
    edge_statements_as(edges, labels, true)
}

fn edge_statements_as(
    edges: &[EdgeRec],
    labels: &BTreeMap<String, Option<String>>,
    delete: bool,
) -> Vec<(String, Parameters)> {
    type Shape = (String, String, String, String, String, Vec<String>);
    let mut order: Vec<Shape> = Vec::new();
    let mut groups: BTreeMap<Shape, Vec<Value>> = BTreeMap::new();
    for r in edges {
        let shape: Shape = (
            r.start.space.clone(),
            r.start.key.clone(),
            r.end.space.clone(),
            r.end.key.clone(),
            r.ty.clone(),
            r.props.iter().map(|(k, _)| k.clone()).collect(),
        );
        let mut fields: Vec<(Arc<str>, Value)> = Vec::with_capacity(2 + r.props.len());
        fields.push((Arc::from("s"), r.start.value.clone()));
        fields.push((Arc::from("e"), r.end.value.clone()));
        for (j, (_, v)) in r.props.iter().enumerate() {
            fields.push((Arc::from(format!("p{j}").as_str()), v.clone()));
        }
        let rec = Value::Record(fields.into());
        match groups.get_mut(&shape) {
            Some(g) => g.push(rec),
            None => {
                order.push(shape.clone());
                groups.insert(shape, vec![rec]);
            }
        }
    }
    order
        .into_iter()
        .map(|shape| {
            let list = groups.remove(&shape).unwrap_or_default();
            let (ss, sk, es, ek, ty, keys) = shape;
            let ends = format!(
                "USE {GRAPH} FOR r IN $rows MATCH {}, {}",
                node_pattern("a", labels.get(&ss).and_then(Option::as_ref), &sk, "r.s"),
                node_pattern("b", labels.get(&es).and_then(Option::as_ref), &ek, "r.e"),
            );
            let gql = if delete {
                format!("{ends} MATCH (a)-[x:{}]->(b) DELETE x", quote(&ty))
            } else {
                format!(
                    "{ends} INSERT (a)-[:{}{}]->(b)",
                    quote(&ty),
                    props_text(&keys)
                )
            };
            (
                gql,
                Parameters::from([("rows".to_owned(), Value::List(list.into()))]),
            )
        })
        .collect()
}

fn props_text(keys: &[String]) -> String {
    if keys.is_empty() {
        return String::new();
    }
    let items: Vec<String> = keys
        .iter()
        .enumerate()
        .map(|(j, k)| format!("{}: r.p{j}", quote(k)))
        .collect();
    format!(" {{{}}}", items.join(", "))
}

fn labels_text(labels: &[String]) -> String {
    if labels.is_empty() {
        String::new()
    } else {
        let q: Vec<String> = labels.iter().map(|l| quote(l)).collect();
        format!(":{}", q.join("&"))
    }
}

/// The statements that create `nodes`: one `FOR r IN $rows INSERT (:L&…
/// {k: r.p0, …})` per shape (sorted labels, property keys).
#[must_use]
pub fn node_statements(nodes: &[NodeRec]) -> Vec<(String, Parameters)> {
    type Shape = (Vec<String>, Vec<String>);
    let mut order: Vec<Shape> = Vec::new();
    let mut groups: BTreeMap<Shape, Vec<Value>> = BTreeMap::new();
    for n in nodes {
        let mut labels = n.labels.clone();
        labels.sort();
        labels.dedup();
        let shape: Shape = (labels, n.props.iter().map(|(k, _)| k.clone()).collect());
        let fields: Vec<(Arc<str>, Value)> = n
            .props
            .iter()
            .enumerate()
            .map(|(j, (_, v))| (Arc::from(format!("p{j}").as_str()), v.clone()))
            .collect();
        let rec = Value::Record(fields.into());
        match groups.get_mut(&shape) {
            Some(g) => g.push(rec),
            None => {
                order.push(shape.clone());
                groups.insert(shape, vec![rec]);
            }
        }
    }
    order
        .into_iter()
        .map(|shape| {
            let list = groups.remove(&shape).unwrap_or_default();
            let (labels, keys) = shape;
            let gql = format!(
                "USE {GRAPH} FOR r IN $rows INSERT ({}{})",
                labels_text(&labels),
                props_text(&keys)
            );
            (
                gql,
                Parameters::from([("rows".to_owned(), Value::List(list.into()))]),
            )
        })
        .collect()
}

/// Runs `stmts` in one serializable transaction of `s`, each statement with
/// the next of `params` (its parameters, owned); returns the summed
/// counters.
fn in_transaction(
    run: &PerfRunData,
    s: &lpg::Session,
    stmts: &[(String, Parameters)],
    mut params: impl Iterator<Item = Parameters>,
) -> Result<lpg::Counters, lpg::Error> {
    // Concurrent readers must not check a result while this runs.
    let _write = run.ext().write_guard();
    run.block_on(async {
        let tx = s.begin(lpg::TransactionOptions::default()).await?;
        let mut c = lpg::Counters::default();
        for (gql, _) in stmts {
            let p = params.next().unwrap_or_default();
            let r: Result<(), lpg::Error> = async {
                let mut st = tx.execute(gql, p).await?;
                while st.next().await?.is_some() {}
                if let Some(sum) = st.summary() {
                    add_counters(&mut c, &sum.counters);
                }
                Ok(())
            }
            .await;
            if let Err(e) = r {
                let _ = tx.rollback().await;
                return Err(e);
            }
        }
        tx.commit().await?;
        Ok(c)
    })
}

fn add_counters(a: &mut lpg::Counters, b: &lpg::Counters) {
    a.nodes_created += b.nodes_created;
    a.nodes_deleted += b.nodes_deleted;
    a.edges_created += b.edges_created;
    a.edges_deleted += b.edges_deleted;
    a.properties_set += b.properties_set;
    a.labels_added += b.labels_added;
    a.labels_removed += b.labels_removed;
    a.catalog_updates += b.catalog_updates;
}

#[derive(Clone)]
struct TxImport {
    k: usize,
    batch: Option<usize>,
    node_batch: Option<u64>,
    source: String,
    parts: Vec<(PathBuf, Vec<NodeFile>)>,
    src: Option<CsvSource>,
    edges: Arc<Mutex<Option<ElementMaker>>>,
    labels: BTreeMap<String, Option<String>>,
    seed: u64,
    /// As `BulkImport::loaded`.
    loaded: bool,
}

impl PerfTask for TxImport {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let src = csv_source(ctx.run)?;
        let dir = inputs_dir(ctx.run)?.join(unique(&format!("tx{}", self.k), ""));
        let chunks = match self.node_batch {
            Some(b) => {
                let rows: u64 = src
                    .nodes
                    .iter()
                    .map(|f| count_rows(&src.dir.join(&f.file)))
                    .sum::<Result<u64, String>>()
                    .map_err(fatal)?;
                self.k
                    .max(usize::try_from(rows.div_ceil(b.max(1))).unwrap_or(usize::MAX))
            }
            None => self.k,
        };
        self.parts = node_parts(&src, chunks, &dir).map_err(fatal)?;
        let batch = match self.batch {
            Some(b) => b,
            None => super::prop_usize(ctx.run, "tx.size")?,
        };
        let mut maker = ElementMaker::with_batch(ctx.run, batch)?;
        // The edge rows are read in the measured interval; the node rows
        // before them are skipped here.
        loop {
            match maker.next_batch_of(true) {
                Ok(Some(_)) => {}
                Ok(None) | Err(TaskError::NoMoreData) => break,
                Err(e) => return Err(e),
            }
            if maker.iterations > 0 {
                break;
            }
        }
        *self.edges.lock().unwrap_or_else(PoisonError::into_inner) = Some(maker);
        self.labels = space_labels(ctx.run)?;
        self.source = src.name.clone();
        self.src = Some(src);
        self.seed = crate::seeds::stream_seed(ctx.run.seed(), &format!("txi/{}", ctx.thread));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let run = ctx.run;
        let db = database(run)?;
        let src = self.src.clone().ok_or_else(|| fatal("setup did not run"))?;
        let k = self.k;
        let parts = &self.parts;
        let next = AtomicU64::new(0);
        let retries = AtomicU64::new(0);
        let slept = AtomicU64::new(0);
        let reports = &reports_dir(run)?;
        // Nodes: each session takes the next part until none is left.
        let node_counts: Vec<Result<u64, TaskError>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..k)
                .map(|i| {
                    let (db, src, next, retries, slept) = (&db, &src, &next, &retries, &slept);
                    let reports: &Path = reports;
                    let mut rng = crate::seeds::stream(self.seed, &format!("nodes/{i}"));
                    sc.spawn(move || -> Result<u64, TaskError> {
                        let s = run
                            .block_on(db.session(OWNER, None, None))
                            .map_err(|e| lpg_err("open a session", &e))?;
                        let mut n = 0;
                        loop {
                            let c = usize::try_from(next.fetch_add(1, Ordering::Relaxed))
                                .unwrap_or(usize::MAX);
                            let Some((pdir, files)) = parts.get(c) else {
                                break;
                            };
                            if files.is_empty() {
                                continue;
                            }
                            let (sum, r) = retrying(&mut rng, || {
                                let req = request_in(
                                    src,
                                    pdir,
                                    files,
                                    &[],
                                    lpg::ImportMode::Transactional,
                                    reports,
                                );
                                run.block_on(s.import(req))
                            })
                            .map_err(|e| lpg_err("TxImport node part", &e))?;
                            retries.fetch_add(r.retries, Ordering::Relaxed);
                            slept.fetch_add(r.slept_ns, Ordering::Relaxed);
                            n += sum.nodes;
                        }
                        Ok(n)
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(fatal("a TxImport session panicked")))
                })
                .collect()
        });
        let mut total = 0;
        run.ext().bump_data();
        for c in node_counts {
            total += c?;
        }
        // Edges: each session takes the next batch until the source ends.
        let edges = &self.edges;
        let labels = &self.labels;
        let edge_counts: Vec<Result<u64, TaskError>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..k)
                .map(|i| {
                    let (db, retries, slept) = (&db, &retries, &slept);
                    let mut rng = crate::seeds::stream(self.seed, &format!("edges/{i}"));
                    sc.spawn(move || -> Result<u64, TaskError> {
                        let s = run
                            .block_on(db.session(OWNER, None, None))
                            .map_err(|e| lpg_err("open a session", &e))?;
                        let mut n = 0;
                        loop {
                            let batch = {
                                let mut g = edges.lock().unwrap_or_else(PoisonError::into_inner);
                                let Some(m) = g.as_mut() else { break };
                                match m.next_batch_of(false) {
                                    Ok(Some(b)) if m.iterations == 0 => b,
                                    Ok(_) | Err(TaskError::NoMoreData) => break,
                                    Err(e) => return Err(e),
                                }
                            };
                            let stmts = edge_statements(&batch.edges, labels);
                            // Built here, in the window, by design (`setup`).
                            let (c, r) = retrying(&mut rng, || {
                                in_transaction(
                                    run,
                                    &s,
                                    &stmts,
                                    stmts.iter().map(|(_, p)| p.clone()),
                                )
                            })
                            .map_err(|e| lpg_err("TxImport edge batch", &e))?;
                            retries.fetch_add(r.retries, Ordering::Relaxed);
                            slept.fetch_add(r.slept_ns, Ordering::Relaxed);
                            n += c.edges_created;
                        }
                        Ok(n)
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(fatal("a TxImport session panicked")))
                })
                .collect()
        });
        for c in edge_counts {
            total += c?;
        }
        // Relaxed: the sessions' threads were joined above.
        record_retries(
            ctx,
            Retried {
                retries: retries.load(Ordering::Relaxed),
                slept_ns: slept.load(Ordering::Relaxed),
            },
        );
        self.loaded = true;
        run.ext().push_size(run.config().round(), total);
        Ok(total)
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        *self.edges.lock().unwrap_or_else(PoisonError::into_inner) = None;
        for (p, _) in self.parts.drain(..) {
            let _ = std::fs::remove_dir_all(&p);
            if let Some(parent) = p.parent() {
                let _ = std::fs::remove_dir(parent);
            }
        }
        ctx.run.ext().record_load(&self.source, self.loaded);
        if std::mem::take(&mut self.loaded) && ctx.run.database().is_some() {
            check_load(ctx, &self.source.clone())?;
        }
        Ok(())
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(TxImport {
            k: self.k,
            batch: self.batch,
            node_batch: self.node_batch,
            source: String::new(),
            parts: Vec::new(),
            src: None,
            edges: Arc::new(Mutex::new(None)),
            labels: BTreeMap::new(),
            seed: 0,
            loaded: false,
        })
    }
}

fn count_rows(path: &Path) -> Result<u64, String> {
    let mut r = csv::Reader::from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut n = 0;
    let mut rec = csv::StringRecord::new();
    while r
        .read_record(&mut rec)
        .map_err(|e| format!("{}: {e}", path.display()))?
    {
        n += 1;
    }
    Ok(n)
}

/// What a GQL write task does with its batch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Write {
    AddNodes,
    AddEdges,
    Update {
        prop: String,
        key: String,
        ty: super::values::PropType,
    },
    SetLabel {
        label: String,
        key: String,
    },
    RemoveLabel {
        label: String,
        key: String,
    },
    Delete {
        detach: bool,
        key: String,
    },
}

impl Write {
    fn nodes(&self) -> Option<bool> {
        match self {
            Write::AddEdges => Some(false),
            Write::Delete { .. } => None,
            _ => Some(true),
        }
    }
}

#[derive(Clone)]
struct BatchWrite {
    what: Write,
    /// The statements of each transaction of the run, built in `setup`
    /// (rmp #286), dropped in `tear_down`: both outside the measured
    /// window.
    prepared: Option<Vec<Vec<(String, Parameters)>>>,
    /// A second copy of each statement's parameters, made in `setup`
    /// (rmp #293): the first attempt of each transaction moves it into
    /// lpg, so no parameter is cloned inside the window; a retry after a
    /// concurrency abort clones from `prepared` (rare, and counted).
    first: Option<Vec<Vec<Parameters>>>,
    labels: Option<BTreeMap<String, Option<String>>>,
    tx_size: usize,
}

/// The key value of node `n` under `key`.
fn key_of(n: &NodeRec, key: &str) -> Result<Value, TaskError> {
    n.props
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .ok_or_else(|| {
            fatal(format!(
                "a source node has no property {key:?} to match it by (task parameter key=…)"
            ))
        })
}

/// One `FOR r IN $rows MATCH (n:L {key: r.k}) <action>` per label set of
/// `nodes`; `extra` adds fields to each row record.
fn match_statements(
    nodes: &[NodeRec],
    key: &str,
    action: &str,
    mut extra: impl FnMut() -> Vec<(Arc<str>, Value)>,
) -> Result<Vec<(String, Parameters)>, TaskError> {
    let mut groups: BTreeMap<Vec<String>, Vec<Value>> = BTreeMap::new();
    let mut order = Vec::new();
    for n in nodes {
        let mut labels = n.labels.clone();
        labels.sort();
        labels.dedup();
        let mut fields: Vec<(Arc<str>, Value)> = vec![(Arc::from("k"), key_of(n, key)?)];
        fields.extend(extra());
        let rec = Value::Record(fields.into());
        match groups.get_mut(&labels) {
            Some(g) => g.push(rec),
            None => {
                order.push(labels.clone());
                groups.insert(labels, vec![rec]);
            }
        }
    }
    Ok(order
        .into_iter()
        .map(|labels| {
            let list = groups.remove(&labels).unwrap_or_default();
            let gql = format!(
                "USE {GRAPH} FOR r IN $rows MATCH (n{} {{{}: r.k}}) {action}",
                labels_text(&labels),
                quote(key)
            );
            (
                gql,
                Parameters::from([("rows".to_owned(), Value::List(list.into()))]),
            )
        })
        .collect())
}

/// Transactions' statements the write tasks built: in all, and while the
/// building thread counted as measured code (inside a task's logic). The
/// second must stay 0 (rmp #286): [`statement_builds`].
static BUILDS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Statements' parameters of the write tasks (rmp #293): copied in
/// `setup`, moved from that copy into lpg, cloned for a retry, and cloned
/// while the thread counted as measured code: [`parameter_uses`].
static PARAMS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

/// How many statements' parameters the write tasks copied in `setup`,
/// moved from that copy into lpg, cloned (retries after a concurrency
/// abort only), and cloned inside measured code, since the process
/// started (rmp #293: a retry's clone is in the window, and only a
/// retry's).
#[must_use]
pub fn parameter_uses() -> (u64, u64, u64, u64) {
    (
        PARAMS[0].load(Ordering::Relaxed),
        PARAMS[1].load(Ordering::Relaxed),
        PARAMS[2].load(Ordering::Relaxed),
        PARAMS[3].load(Ordering::Relaxed),
    )
}

/// How many transactions' statements the write tasks (`AddNodes`,
/// `AddEdges`, `UpdateProps`, `SetLabel`, `RemoveLabel`, `Delete`) built
/// since the process started, and how many of them inside measured code
/// (rmp #286: always 0, since `setup` builds them).
#[must_use]
pub fn statement_builds() -> (u64, u64) {
    (
        BUILDS[0].load(Ordering::Relaxed),
        BUILDS[1].load(Ordering::Relaxed),
    )
}

impl BatchWrite {
    /// The statements of one transaction's share of the batch.
    fn statements(
        &self,
        nodes: &[NodeRec],
        edges: &[EdgeRec],
        base: u64,
    ) -> Result<Vec<(String, Parameters)>, TaskError> {
        // Relaxed: independent event counts, read after the run.
        BUILDS[0].fetch_add(1, Ordering::Relaxed);
        if crate::probes::alloc::measuring() {
            BUILDS[1].fetch_add(1, Ordering::Relaxed);
        }
        let labels = self
            .labels
            .as_ref()
            .ok_or_else(|| fatal("setup did not run"))?;
        Ok(match &self.what {
            Write::AddNodes => node_statements(nodes),
            Write::AddEdges => edge_statements(edges, labels),
            Write::Update { prop, key, ty } => {
                let action = format!("SET n.{} = r.v", quote(prop));
                let mut values = Vec::with_capacity(nodes.len());
                for n in nodes {
                    let k = key_of(n, key)?;
                    let h = crate::seeds::stream_seed(base, &format!("{k:?}"));
                    values.push(ty.value(h).map_err(fatal)?);
                }
                let mut it = values.into_iter();
                match_statements(nodes, key, &action, || {
                    vec![(Arc::from("v"), it.next().unwrap_or(Value::Null))]
                })?
            }
            Write::SetLabel { label, key } => {
                match_statements(nodes, key, &format!("SET n:{}", quote(label)), Vec::new)?
            }
            Write::RemoveLabel { label, key } => {
                match_statements(nodes, key, &format!("REMOVE n:{}", quote(label)), Vec::new)?
            }
            Write::Delete { detach, key } => {
                let mut out = match_statements(
                    nodes,
                    key,
                    if *detach {
                        "DETACH DELETE n"
                    } else {
                        "NODETACH DELETE n"
                    },
                    Vec::new,
                )?;
                out.extend(edge_delete_statements(edges, labels));
                out
            }
        })
    }
}

impl PerfTask for BatchWrite {
    /// Draws the run's batch and builds every transaction's statements
    /// and parameters (rmp #286): framework work, outside the measured
    /// window, as Lucene's `AddDocTask` makes its document in `setup`
    /// and times only `IndexWriter.addDocument` (lucene/benchmark
    /// `byTask/tasks/AddDocTask.java`, Apache-2.0).
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        if self.labels.is_none() {
            self.labels = Some(space_labels(ctx.run)?);
        }
        self.tx_size = super::prop_usize(ctx.run, "tx.size")?;
        let mut sources = ctx.run.sources();
        let maker = sources.elements(ctx.run)?;
        let b = match self.what.nodes() {
            Some(nodes) => match maker.next_batch_of(nodes)? {
                Some(b) => b,
                None if nodes => return Err(TaskError::NoMoreData),
                None => {
                    return Err(fatal(
                        "AddEdges: the source's next elements are nodes, which are not written \
                         yet; run AddNodes until it ends first",
                    ));
                }
            },
            None => maker.next_batch()?,
        };
        // The values of `UpdateProps`: the static seed, the property and
        // the round (module documentation).
        let base = match &self.what {
            Write::Update { prop, .. } => crate::seeds::stream_seed(
                ctx.run.static_seed()?,
                &format!("update/{prop}/round {}", ctx.run.config().round()),
            ),
            _ => 0,
        };
        let step = self.tx_size.max(1);
        let mut prepared =
            Vec::with_capacity(b.nodes.len().div_ceil(step) + b.edges.len().div_ceil(step));
        for chunk in b.nodes.chunks(step) {
            prepared.push(self.statements(chunk, &[], base)?);
        }
        for chunk in b.edges.chunks(step) {
            prepared.push(self.statements(&[], chunk, base)?);
        }
        // rmp #293: the copy the first attempts move into lpg.
        let copies: usize = prepared.iter().map(Vec::len).sum();
        // Relaxed: independent event counts, read after the run.
        PARAMS[0].fetch_add(copies as u64, Ordering::Relaxed);
        self.first = Some(
            prepared
                .iter()
                .map(|stmts| stmts.iter().map(|(_, p)| p.clone()).collect())
                .collect(),
        );
        self.prepared = Some(prepared);
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let prepared = self
            .prepared
            .as_ref()
            .ok_or_else(|| fatal("setup did not run"))?;
        let first = self
            .first
            .take()
            .ok_or_else(|| fatal("setup did not run"))?;
        let l = lease(ctx.run)?;
        let mut rng = ctx.run.stream(&format!("write/{}", ctx.thread));
        let mut total = lpg::Counters::default();
        let mut retries = Retried::default();
        let r: Result<(), TaskError> = (|| {
            for (stmts, own) in prepared.iter().zip(first) {
                let mut own = Some(own);
                let attempt = || {
                    let n = stmts.len() as u64;
                    // Relaxed: independent event counts, read after the run.
                    match own.take() {
                        Some(p) => {
                            PARAMS[1].fetch_add(n, Ordering::Relaxed);
                            in_transaction(ctx.run, l.session(), stmts, p.into_iter())
                        }
                        None => {
                            PARAMS[2].fetch_add(n, Ordering::Relaxed);
                            if crate::probes::alloc::measuring() {
                                PARAMS[3].fetch_add(n, Ordering::Relaxed);
                            }
                            let p = stmts.iter().map(|(_, p)| p.clone());
                            in_transaction(ctx.run, l.session(), stmts, p)
                        }
                    }
                };
                let (c, n) = retrying(&mut rng, attempt).map_err(|e| lpg_err("write", &e))?;
                add_counters(&mut total, &c);
                retries.add(n);
            }
            Ok(())
        })();
        l.release(ctx.run);
        ctx.run.ext().bump_data();
        r?;
        record_retries(ctx, retries);
        Ok(match &self.what {
            Write::AddNodes => total.nodes_created,
            Write::AddEdges => total.edges_created,
            Write::Update { .. } => total.properties_set,
            Write::SetLabel { .. } => total.labels_added,
            Write::RemoveLabel { .. } => total.labels_removed,
            Write::Delete { .. } => total.nodes_deleted + total.edges_deleted,
        })
    }

    /// Drops the run's statements outside the measured window (rmp #286).
    fn tear_down(&mut self, _ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.prepared = None;
        self.first = None;
        Ok(())
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(BatchWrite {
            what: self.what.clone(),
            prepared: None,
            first: None,
            labels: None,
            tx_size: 0,
        })
    }

    fn log_message(&self, runs: u64) -> String {
        format!("processed {runs} write batches")
    }
}

/// Where a `GqlWrite` statement comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StatementSource {
    Inline(String),
    Category { name: String, file: Option<String> },
}

/// `GqlWrite`: one GQL write statement (module documentation).
#[derive(Clone)]
struct StatementWrite {
    source: StatementSource,
    expected: Option<String>,
    gql: Option<String>,
}

impl StatementWrite {
    fn from_spec(s: &TaskSpec) -> Result<StatementWrite, String> {
        let text = s
            .params
            .as_deref()
            .ok_or("needs gql=<statement> or category=<name>")?;
        // Everything after a top-level `gql=` is the statement.
        let parts = super::split_top(text, ',')?;
        let at = parts
            .iter()
            .position(|p| p.trim_start().starts_with("gql="));
        let (head, gql) = match at {
            Some(i) => {
                let rest = parts[i..].join(",");
                let g = rest.trim_start()["gql=".len()..].trim().to_owned();
                if g.is_empty() {
                    return Err("gql= holds no statement".to_owned());
                }
                (parts[..i].join(","), Some(g))
            }
            None => (text.to_owned(), None),
        };
        let (pos, named) = split_params(Some(&head));
        if let Some(p) = pos.first() {
            return Err(format!("unexpected parameter {p:?}"));
        }
        for k in named.keys() {
            if !matches!(k.as_str(), "category" | "file" | "expected") {
                return Err(format!("unknown parameter {k}"));
            }
        }
        let source = match (gql, named.get("category")) {
            (Some(g), None) => StatementSource::Inline(g),
            (None, Some(c)) => StatementSource::Category {
                name: c.clone(),
                file: named.get("file").cloned(),
            },
            (Some(_), Some(_)) => return Err("give gql= or category=, not both".to_owned()),
            (None, None) => return Err("needs gql=<statement> or category=<name>".to_owned()),
        };
        if matches!(source, StatementSource::Inline(_)) && named.contains_key("file") {
            return Err("file= applies to category= only".to_owned());
        }
        Ok(StatementWrite {
            source,
            expected: named.get("expected").cloned(),
            gql: None,
        })
    }
}

impl PerfTask for StatementWrite {
    fn check_items(&self) -> Vec<CheckItem> {
        vec![match &self.source {
            StatementSource::Inline(g) => CheckItem::Gql {
                what: "gql=".to_owned(),
                text: g.clone(),
                bind: false,
            },
            StatementSource::Category { name, file } => CheckItem::TaskFile {
                property: "tasks.file",
                default: None,
                file: file.clone(),
                category: Some(name.clone()),
                params: crate::task::TaskParams::Unbound,
            },
        }]
    }

    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        if self.gql.is_some() {
            return Ok(());
        }
        match &self.source {
            StatementSource::Inline(g) => self.gql = Some(g.clone()),
            StatementSource::Category { name, file } => {
                let file = match file {
                    Some(f) => f.clone(),
                    None => crate::feeds::required(ctx.run, "tasks.file")?,
                };
                let path = ctx.run.base_dir().join(&file);
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| fatal(format!("GqlWrite {}: {e}", path.display())))?;
                let entries = crate::feeds::query_maker::parse_tasks(&text)
                    .map_err(|e| fatal(format!("{}: {e}", path.display())))?;
                let e = entries
                    .into_iter()
                    .find(|e| e.category == *name)
                    .ok_or_else(|| fatal(format!("{}: no category {name}", path.display())))?;
                let ph = crate::feeds::query_maker::placeholders(&e.gql);
                if !ph.is_empty() {
                    return Err(fatal(format!(
                        "GqlWrite category {name}: the statement has parameters ${}, which GqlWrite \
                         does not bind",
                        ph.join(", $")
                    )));
                }
                if self.expected.is_none() {
                    self.expected = crate::feeds::query_maker::Expectations::new(ctx.run)
                        .of(&e, &Parameters::new())?;
                }
                self.gql = Some(e.gql);
            }
        }
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let gql = self.gql.clone().ok_or_else(|| fatal("setup did not run"))?;
        let v0 = ctx.run.ext().data_version();
        let l = lease(ctx.run)?;
        let r = super::run_gql(ctx.run, l.session(), &gql, Parameters::new());
        l.release(ctx.run);
        let (d, summary) = r.map_err(|e| lpg_err("GqlWrite", &e))?;
        let c = summary.map(|s| s.counters).unwrap_or_default();
        if c.contains_updates() {
            ctx.run.ext().bump_data();
        }
        let records = c.nodes_created
            + c.nodes_deleted
            + c.edges_created
            + c.edges_deleted
            + c.properties_set
            + c.labels_added
            + c.labels_removed;
        let digest = d.finish();
        let text = format!(
            "{digest} | nodes +{} -{} edges +{} -{} properties {} labels +{} -{}",
            c.nodes_created,
            c.nodes_deleted,
            c.edges_created,
            c.edges_deleted,
            c.properties_set,
            c.labels_added,
            c.labels_removed
        );
        crate::ext::record_text(ctx, "checksum", &text);
        if let Some(e) = &self.expected {
            let ok = match e.trim().parse::<u64>() {
                Ok(n) => n == records,
                Err(_) => crate::digest::matches_expected(&digest, e),
            };
            if crate::task::planted_wrong() || !ok {
                return Err(TaskError::Fatal(format!(
                    "GqlWrite {gql}: expected {e}, got {records} records, {text}"
                )));
            }
        }
        ctx.check(&format!("GqlWrite | {gql} | data v{v0}"), &text)?;
        Ok(records)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn log_message(&self, runs: u64) -> String {
        format!("{runs} GqlWrite statements")
    }
}

struct DigestTask {
    line: usize,
    /// The location of the next run's export, registered in `setup`
    /// (rmp #297) and released in `tear_down`.
    export: Option<DiscardingExport>,
}

impl PerfTask for DigestTask {
    /// Registers the discarding location of the export (rmp #297):
    /// framework work, outside the window.
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.export = None;
        self.export = Some(DiscardingExport::register(ctx.run)?);
        Ok(())
    }

    /// lpg's export of the graph alone (rmp #287): into a location that
    /// discards its bytes, so the window holds neither file I/O nor the
    /// digest's parsing and hashing, nor the location's registration
    /// (rmp #297).
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let bytes = self
            .export
            .as_ref()
            .ok_or_else(|| fatal("GraphDigest: no export location (setup did not run)"))?
            .export(ctx.run)?;
        #[allow(clippy::cast_precision_loss)]
        crate::ext::record(ctx, "export_bytes", bytes as f64);
        Ok(1)
    }

    /// The digest, from a second export after the window: framework work,
    /// counted in the enclosing sequence's `fwk[ms]` (rmp #272, #287).
    /// Nothing writes between the two exports on this thread; a
    /// concurrent writer would change the digest of either export.
    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        // The measured export's location is released first.
        self.export = None;
        let d = graph_digest(ctx.run)?;
        let key = format!(
            "graph digest at line {} round {}",
            self.line,
            ctx.run.config().round()
        );
        ctx.check(&key, &d.text())
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(DigestTask {
            line: self.line,
            export: None,
        })
    }
}

/// Registers the ingestion tasks.
pub fn register(r: &mut Registry) {
    r.register("BulkImport", |s: &TaskSpec| {
        let (pos, named) = split_params(s.params.as_deref());
        if let Some(p) = pos.first() {
            return Err(format!("unexpected parameter {p:?}: BulkImport(threads=4)"));
        }
        let mut threads = None;
        for (k, v) in &named {
            match k.as_str() {
                "threads" => {
                    let n: usize = v.parse().map_err(|e| format!("threads: {e}"))?;
                    threads =
                        Some(std::num::NonZeroUsize::new(n).ok_or("threads must be at least 1")?);
                }
                _ => return Err(format!("unknown parameter {k}")),
            }
        }
        Ok(Box::new(BulkImport {
            threads,
            req: None,
            session: None,
            source: String::new(),
            loaded: false,
        }) as Box<dyn PerfTask>)
    });
    r.register("TxImport", |s: &TaskSpec| {
        let (pos, named) = split_params(s.params.as_deref());
        let k: usize = pos
            .first()
            .ok_or("needs K, the number of sessions: TxImport(4)")?
            .parse()
            .map_err(|e| format!("K: {e}"))?;
        if k == 0 {
            return Err("K must be at least 1".to_owned());
        }
        let num = |name: &str| -> Result<Option<u64>, String> {
            named
                .get(name)
                .map(|v| v.parse::<u64>().map_err(|e| format!("{name}: {e}")))
                .transpose()
        };
        Ok(Box::new(TxImport {
            k,
            batch: num("batch")?.map(|b| usize::try_from(b).unwrap_or(usize::MAX)),
            node_batch: num("node_batch")?,
            source: String::new(),
            parts: Vec::new(),
            src: None,
            edges: Arc::new(Mutex::new(None)),
            labels: BTreeMap::new(),
            seed: 0,
            loaded: false,
        }) as Box<dyn PerfTask>)
    });
    let write = |what: Write| -> Box<dyn PerfTask> {
        Box::new(BatchWrite {
            what,
            prepared: None,
            first: None,
            labels: None,
            tx_size: 0,
        })
    };
    r.register("AddNodes", move |s: &TaskSpec| {
        no_params(s)?;
        Ok(write(Write::AddNodes))
    });
    r.register("AddEdges", move |s: &TaskSpec| {
        no_params(s)?;
        Ok(write(Write::AddEdges))
    });
    let key = |n: &BTreeMap<String, String>| n.get("key").cloned().unwrap_or_else(|| "id".into());
    r.register("UpdateProps", move |s: &TaskSpec| {
        let (_, n) = split_params(s.params.as_deref());
        let len: usize = match n.get("len") {
            Some(v) => v.parse().map_err(|e| format!("len: {e}"))?,
            None => 8,
        };
        let ty = super::values::PropType::parse(n.get("type").map_or("int", String::as_str), len)?;
        Ok(write(Write::Update {
            prop: n.get("prop").cloned().unwrap_or_else(|| "u".into()),
            key: key(&n),
            ty,
        }))
    });
    r.register("GqlWrite", |s: &TaskSpec| {
        Ok(Box::new(StatementWrite::from_spec(s)?) as Box<dyn PerfTask>)
    });
    r.register("SetLabel", move |s: &TaskSpec| {
        let (_, n) = split_params(s.params.as_deref());
        let label = n.get("label").cloned().ok_or("needs label=L")?;
        Ok(write(Write::SetLabel {
            label,
            key: key(&n),
        }))
    });
    r.register("RemoveLabel", move |s: &TaskSpec| {
        let (_, n) = split_params(s.params.as_deref());
        let label = n.get("label").cloned().ok_or("needs label=L")?;
        Ok(write(Write::RemoveLabel {
            label,
            key: key(&n),
        }))
    });
    r.register("DeleteElements", move |s: &TaskSpec| {
        let (_, n) = split_params(s.params.as_deref());
        let detach = match n.get("detach").map(String::as_str) {
            None | Some("true") => true,
            Some("false") => false,
            Some(o) => return Err(format!("detach takes true or false, not {o:?}")),
        };
        Ok(write(Write::Delete {
            detach,
            key: key(&n),
        }))
    });
    r.register("GraphDigest", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(DigestTask {
            line: s.line,
            export: None,
        }) as Box<dyn PerfTask>)
    });
}

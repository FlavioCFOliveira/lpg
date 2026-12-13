//! Ingestion tasks and the graph digest (TS-30 Tasks: Ingestion; rmp
//! #119), after Lucene's `AddDocTask` and `UpdateDocTask`
//! (`lucene/benchmark/.../byTask/tasks/` @ `3d903e3`, Apache-2.0) and
//! sprint 9's two load paths (lpg `src/test_support/datasets/ingest.rs`,
//! rmp #108; lpg's own code, MIT).
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `BulkImport` | one `ImportMode::FastLoad` request of the whole source | nodes + edges imported |
//! | `TxImport(K[, batch=B][, node_batch=N])` | *K* sessions import disjoint node parts by `ImportMode::Transactional` requests, then create the edges by GQL batches of *B* edges | nodes + edges written |
//! | `AddNodes` | the nodes of the next `ElementMaker` batch, `INSERT` in transactions of `tx.size` | nodes created |
//! | `AddEdges` | the edges of the next batch, `MATCH … INSERT` | edges created |
//! | `UpdateProps([prop=u][, key=id])` | `SET n.<prop>` on the nodes of the next batch | properties set |
//! | `SetLabel(label=L[, key=id])`, `RemoveLabel(label=L[, key=id])` | `SET n:L`, `REMOVE n:L` (GD02) | labels added or removed |
//! | `DeleteElements([detach=true][, key=id])` | `[DETACH \| NODETACH] DELETE` of the nodes, or `DELETE` of the edges, of the next batch (GD04) | nodes + edges deleted |
//! | `GraphDigest` | the sprint 9 graph digest, recorded as a result check | 1 |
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
//! **Write tasks** draw kind-pure batches (`ElementMaker::next_batch_of`):
//! a node task meeting the source's edges ends `: *` (no more nodes); an
//! edge task meeting nodes fails, since their nodes are not written yet.
//! Nodes are matched by their labels and the property `key` (default
//! `id`, the synthetic source's key).
//!
//! **Digest.** After `BulkImport` and `TxImport`, and in `GraphDigest`,
//! the graph is exported in JSON Lines into the inputs directory, its
//! sprint 9 digest computed ([`crate::digest`]) and recorded as the result
//! check `graph digest after loading <graph.source>` (or `… at line L
//! round R` for `GraphDigest`), so that every load of one source, and both
//! competitors, must give the same graph. The export after a load runs in
//! the unmeasured `tear_down`.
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
use crate::feeds::element_maker::{Batch, EdgeRec, ElementMaker, NodeRec};
use crate::feeds::graph_source::{GraphSource, TableKind};
use crate::run::PerfRunData;
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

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
/// `:TYPE`), the elements `ElementMaker` gives, in its order and with its
/// seed.
fn synthetic_csv(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let ext = run.ext();
    let mut cached = ext.synthetic_csv();
    // One directory per synthetic shape: the `synthetic.*` properties may
    // change by round.
    let dir = inputs_dir(run)?.join(format!(
        "synthetic-{:016x}",
        crate::seeds::murmur3(synthetic_name(run).as_bytes())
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
    nodes.write_record(["id:ID(N)"]).map_err(csv_err)?;
    edges
        .write_record([":START_ID(N)", ":END_ID(N)", ":TYPE"])
        .map_err(csv_err)?;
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
            let id = n
                .props
                .iter()
                .find(|(k, _)| k == "id")
                .map(|(_, v)| value_text(v))
                .unwrap_or_default();
            nodes.write_record([id]).map_err(csv_err)?;
        }
        for e in &b.edges {
            edges
                .write_record([
                    value_text(&e.start.value),
                    value_text(&e.end.value),
                    e.ty.clone(),
                ])
                .map_err(csv_err)?;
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
    format!(
        "synthetic nodes={} edges={} types={} skew={}",
        g("synthetic.nodes"),
        g("synthetic.edges"),
        g("synthetic.types"),
        g("synthetic.skew")
    )
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Int(i) => i.to_string(),
        Value::String(s) => s.to_string(),
        other => format!("{other:?}"),
    }
}

/// The CSV files of `graph.source`.
fn csv_source(run: &PerfRunData) -> Result<CsvSource, TaskError> {
    let spec = run
        .config()
        .get_str("graph.source")
        .map(str::to_owned)
        .ok_or_else(|| fatal("the property graph.source is required by the ingestion tasks"))?;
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
    let src = GraphSource::open(run.datasets_dir(), &spec)?;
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
        name: spec,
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
    let db = database(run)?;
    let dir = inputs_dir(run)?.join(unique("digest", ""));
    std::fs::create_dir_all(&dir).map_err(|e| fatal(format!("create {}: {e}", dir.display())))?;
    let r = run.block_on(async {
        let s = db.session(OWNER, None, None).await?;
        s.export(
            lpg::ExportScope::Graph(GRAPH.to_owned()),
            lpg::Format::JsonLines,
            &dir,
            &["graph.jsonl"],
        )
        .await
    });
    let out = match r {
        Ok(_) => crate::digest::graph_digest_of_jsonl(&dir.join("graph.jsonl")).map_err(fatal),
        Err(e) => Err(lpg_err("export the graph for its digest", &e)),
    };
    let _ = std::fs::remove_dir_all(&dir);
    out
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
    req: Option<lpg::ImportRequest>,
    session: Option<lpg::Session>,
    source: String,
}

impl PerfTask for BulkImport {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let src = csv_source(ctx.run)?;
        let dir = src.dir.clone();
        self.req = Some(request(
            ctx.run,
            &src,
            &dir,
            &src.nodes,
            &src.edges,
            lpg::ImportMode::FastLoad,
        )?);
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
        let sum = ctx
            .run
            .block_on(s.import(req))
            .map_err(|e| lpg_err("BulkImport", &e))?;
        ctx.run.ext().bump_data();
        Ok(sum.nodes + sum.edges)
    }

    fn tear_down(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.session = None;
        if ctx.run.database().is_some() {
            check_load(ctx, &self.source.clone())?;
        }
        Ok(())
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(BulkImport {
            req: None,
            session: None,
            source: String::new(),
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

/// Runs `attempt` until it succeeds, again after each concurrency abort,
/// at most [`MAX_RETRIES`] times more; returns its value and the retries.
fn retrying<T>(
    rng: &mut ChaCha8Rng,
    mut attempt: impl FnMut() -> Result<T, lpg::Error>,
) -> Result<(T, u64), lpg::Error> {
    let mut retries = 0;
    for n in 0..=MAX_RETRIES {
        match attempt() {
            Ok(v) => return Ok((v, retries)),
            Err(e) if concurrency_abort(&e) && n < MAX_RETRIES => {
                std::thread::sleep(retry_delay(n, rng));
                retries += 1;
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
    let spec = run.config().get_str("graph.source").map(str::to_owned);
    let Some(spec) = spec else {
        return Err(fatal(
            "the property graph.source is required by the ingestion tasks",
        ));
    };
    if spec == "synthetic" {
        return Ok(BTreeMap::from([("N".to_owned(), Some("N".to_owned()))]));
    }
    let src = GraphSource::open(run.datasets_dir(), &spec)?;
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

/// Runs `stmts` in one serializable transaction of `s`; returns the summed
/// counters.
fn in_transaction(
    run: &PerfRunData,
    s: &lpg::Session,
    stmts: &[(String, Parameters)],
) -> Result<lpg::Counters, lpg::Error> {
    run.block_on(async {
        let tx = s.begin(lpg::TransactionOptions::default()).await?;
        let mut c = lpg::Counters::default();
        for (gql, params) in stmts {
            let r: Result<(), lpg::Error> = async {
                let mut st = tx.execute(gql, params.clone()).await?;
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
        let reports = &reports_dir(run)?;
        // Nodes: each session takes the next part until none is left.
        let node_counts: Vec<Result<u64, TaskError>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..k)
                .map(|i| {
                    let (db, src, next, retries) = (&db, &src, &next, &retries);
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
                            retries.fetch_add(r, Ordering::Relaxed);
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
                    let (db, retries) = (&db, &retries);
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
                            let (c, r) = retrying(&mut rng, || in_transaction(run, &s, &stmts))
                                .map_err(|e| lpg_err("TxImport edge batch", &e))?;
                            retries.fetch_add(r, Ordering::Relaxed);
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
        #[allow(clippy::cast_precision_loss)]
        crate::ext::record(ctx, "retries", retries.load(Ordering::Relaxed) as f64);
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
        if ctx.run.database().is_some() {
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
    Update { prop: String, key: String },
    SetLabel { label: String, key: String },
    RemoveLabel { label: String, key: String },
    Delete { detach: bool, key: String },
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
struct GqlWrite {
    what: Write,
    batch: Option<Batch>,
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

impl GqlWrite {
    /// The statements of one transaction's share of the batch.
    fn statements(
        &self,
        nodes: &[NodeRec],
        edges: &[EdgeRec],
        rng: &mut ChaCha8Rng,
    ) -> Result<Vec<(String, Parameters)>, TaskError> {
        let labels = self
            .labels
            .as_ref()
            .ok_or_else(|| fatal("setup did not run"))?;
        Ok(match &self.what {
            Write::AddNodes => node_statements(nodes),
            Write::AddEdges => edge_statements(edges, labels),
            Write::Update { prop, key } => {
                let action = format!("SET n.{} = r.v", quote(prop));
                match_statements(nodes, key, &action, || {
                    vec![(Arc::from("v"), Value::Int(rng.random_range(0..i64::MAX)))]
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

impl PerfTask for GqlWrite {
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
        self.batch = Some(b);
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let b = self
            .batch
            .take()
            .ok_or_else(|| fatal("setup did not run"))?;
        let l = lease(ctx.run)?;
        let mut rng = ctx.run.stream(&format!("write/{}", ctx.thread));
        let mut total = lpg::Counters::default();
        let mut retries = 0u64;
        let step = self.tx_size.max(1);
        let r: Result<(), TaskError> = (|| {
            for chunk in b.nodes.chunks(step) {
                let stmts = self.statements(chunk, &[], ctx.rng)?;
                let (c, n) = retrying(&mut rng, || in_transaction(ctx.run, l.session(), &stmts))
                    .map_err(|e| lpg_err("write", &e))?;
                add_counters(&mut total, &c);
                retries += n;
            }
            for chunk in b.edges.chunks(step) {
                let stmts = self.statements(&[], chunk, ctx.rng)?;
                let (c, n) = retrying(&mut rng, || in_transaction(ctx.run, l.session(), &stmts))
                    .map_err(|e| lpg_err("write", &e))?;
                add_counters(&mut total, &c);
                retries += n;
            }
            Ok(())
        })();
        l.release(ctx.run);
        ctx.run.ext().bump_data();
        r?;
        #[allow(clippy::cast_precision_loss)]
        crate::ext::record(ctx, "retries", retries as f64);
        Ok(match &self.what {
            Write::AddNodes => total.nodes_created,
            Write::AddEdges => total.edges_created,
            Write::Update { .. } => total.properties_set,
            Write::SetLabel { .. } => total.labels_added,
            Write::RemoveLabel { .. } => total.labels_removed,
            Write::Delete { .. } => total.nodes_deleted + total.edges_deleted,
        })
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(GqlWrite {
            what: self.what.clone(),
            batch: None,
            labels: None,
            tx_size: 0,
        })
    }

    fn log_message(&self, runs: u64) -> String {
        format!("processed {runs} write batches")
    }
}

#[derive(Clone)]
struct DigestTask {
    line: usize,
}

impl PerfTask for DigestTask {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let d = graph_digest(ctx.run)?;
        let text = d.text();
        crate::ext::record_text(ctx, "digest", &text);
        let key = format!(
            "graph digest at line {} round {}",
            self.line,
            ctx.run.config().round()
        );
        ctx.check(&key, &text)?;
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// Registers the ingestion tasks.
pub fn register(r: &mut Registry) {
    r.register("BulkImport", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(BulkImport {
            req: None,
            session: None,
            source: String::new(),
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
        }) as Box<dyn PerfTask>)
    });
    let write = |what: Write| -> Box<dyn PerfTask> {
        Box::new(GqlWrite {
            what,
            batch: None,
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
        Ok(write(Write::Update {
            prop: n.get("prop").cloned().unwrap_or_else(|| "u".into()),
            key: key(&n),
        }))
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
        Ok(Box::new(DigestTask { line: s.line }) as Box<dyn PerfTask>)
    });
}

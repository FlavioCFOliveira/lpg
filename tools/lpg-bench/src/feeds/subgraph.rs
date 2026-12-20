//! Subgraph samples of a dataset (TS-30 Benchmark framework, Feeds; rmp
//! #207, #211): `graph.source=<dataset>[:<part>]:subgraph(n=…, seed=…[,
//! start=…][, types=…])`, the subgraph induced by `n` nodes of the dataset
//! chosen by a seeded random walk, so that a super-linear entry is measured
//! over real-data graphs of growing size (#128's input rules); and
//! `graph.source=graphalytics:<graph>:prefix(n=…)`, the subgraph induced by
//! the BFS-closed prefix of a Graphalytics graph, which keeps part of the
//! reference outputs valid (below).
//!
//! **Prefix** (rmp #211 DECISION 1830; the alternatives measured in
//! FINDING 1812). The vertices ordered by (reference BFS depth from the
//! graph's source vertex, `<graph>-BFS`, then identifier), the first `n`;
//! when the graph's `.properties` lists `sssp`, also the first `n` in
//! (reference SSSP distance, `<graph>-SSSP`, then identifier) order, the
//! union of both. Unreachable vertices come last. What stays exact in the
//! induced subgraph, and why:
//!
//! * **BFS depth of every BFS-prefix vertex.** A vertex at depth d > 0 has a
//!   parent at depth d − 1, which comes earlier in the order, so the whole
//!   shortest path from the source lies in the prefix; and no path of the
//!   subgraph is shorter than in the graph, since every subgraph path is a
//!   graph path.
//! * **SSSP distance of every SSSP-prefix vertex**, by the same argument:
//!   with positive weights (kgs: least weight 0.000135, dota-league:
//!   0.00065, measured over the `.e` files) a vertex's predecessor on a
//!   shortest path has a strictly smaller distance.
//! * **LCC of every vertex whose whole neighbourhood is inside** (the
//!   interior): its neighbours and the edges among them are all induced.
//!
//! Nothing holds for PR, CDLP and WCC, which depend on the whole graph:
//! those kernels are checked only for equal results across runs
//! (luceneutil `verifySame`, [`crate::workloads`] `GraphalyticsKernel`).
//! The prefixes of one graph are nested (the order does not depend on
//! `n`), so a size sweep grows one graph. The unit test
//! `prefix_keeps_the_reference_outputs_it_claims` proves the three claims on
//! random small graphs.
//!
//! **Sampling** (DECISION on rmp #207). Random Walk sampling of Leskovec and
//! Faloutsos, "Sampling from Large Graphs", KDD 2006, §3.3.3 (text read):
//! start at a node, step to a uniformly chosen neighbour, and with
//! probability c = 0.15 fly back to the start; when 100 · n steps have not
//! reached n distinct nodes, start again from another node. The sample is
//! the subgraph induced by the visited nodes (every edge between two of
//! them). The paper finds the random-walk and forest-fire samples best for
//! its scale-down goal, a small graph whose properties resemble the
//! original's, and the random-node induced samples poor at small sizes (no
//! triangles, clustering far off; §4.2, Table 1). Two choices of lpg-bench:
//!
//! * the walk follows edges in both directions, so that a sink of a
//!   directed graph does not end the walk (the paper's walk follows
//!   out-links and restarts when stuck);
//! * the samples of one start and seed are nested: the visit order does
//!   not depend on `n`, so the sample of n₁ < n₂ is a subset of the sample
//!   of n₂, and a size sweep grows one graph.
//!
//! **Parameters.** `n`: the node count, an integer or the name of a
//! property holding it (read in the current round, so a by-round property
//! sweeps the size; a by-round value cannot hold the parentheses of the
//! source, TS-30 Algorithm files); at least the dataset's node count takes
//! every node. `seed` (default 0): selects one of the samples under the
//! static seed. `start`: the identifier of the first node (an edge
//! endpoint the walk then always includes, a source node of an entry for
//! example); else a node drawn by the seed. `types`: edge types separated
//! by `;`; the walk follows, and the sample keeps, only those edges, and
//! the nodes are drawn from their endpoints.
//!
//! **Seeds** (item 8 of rmp #207). The walk's generator is the stream
//! `source/subgraph/<dataset>/<seed>` of the static seed
//! ([`PerfRunData::static_seed`]), never of the iteration seed, so every
//! process of a comparison loads the same graph and passes the load digest
//! check.
//!
//! **Files.** The sample is written as the dataset's CSV files (same names
//! and headers, the kept rows copied field by field) into a directory of
//! the inputs directory named by a hash of the sample; the last sample of
//! the run is kept, and the inputs directory is deleted at the end of the
//! run. Building reads the edge files three times (degrees, adjacency,
//! output), so the memory is the node table and one adjacency array of
//! 2 · m entries, not a copy of the edge list.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::graph_source::{GraphSource, Table, TableKind};
use crate::run::PerfRunData;
use crate::task::TaskError;

/// The restart probability of the walk (the paper's c, §3.3.3).
pub const FLY_BACK: f64 = 0.15;

/// The step budget of one start, in multiples of `n` (the paper's 100 · n).
pub const STEPS_PER_NODE: u64 = 100;

/// The samples of a run: by cache key, the source and, for a prefix, the
/// vertices whose reference outputs hold; and the directory of the last
/// one.
#[derive(Debug, Default)]
pub struct Built {
    sources: BTreeMap<String, GraphSource>,
    prefixes: BTreeMap<String, Arc<PrefixSets>>,
    last_dir: Option<PathBuf>,
}

/// How a sample chooses its nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `:subgraph(…)`: the seeded random walk.
    Walk,
    /// `:prefix(…)`: the BFS-closed (and SSSP-closed) prefix of a
    /// Graphalytics graph.
    Prefix,
}

/// The Graphalytics identifiers of a prefix sample whose reference outputs
/// hold in it (module documentation).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrefixSets {
    /// The BFS-prefix vertices: their reference BFS depths hold.
    pub bfs: BTreeSet<u64>,
    /// The SSSP-prefix vertices, when the graph lists `sssp`: their
    /// reference distances hold.
    pub sssp: Option<BTreeSet<u64>>,
    /// The vertices whose every edge is in the sample: their reference
    /// LCC holds.
    pub interior: BTreeSet<u64>,
    /// Every vertex of the sample.
    pub all: BTreeSet<u64>,
}

/// A parsed subgraph specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The dataset specification before `:subgraph(` or `:prefix(`.
    pub base: String,
    /// The sampling method.
    pub method: Method,
    /// `n` as written: a number or a property name.
    pub n: String,
    /// `seed`.
    pub seed: u64,
    /// `start`.
    pub start: Option<String>,
    /// `types`.
    pub types: Option<Vec<String>>,
}

/// Whether `spec` names a subgraph sample (`:subgraph(` or `:prefix(`).
#[must_use]
pub fn is_subgraph(spec: &str) -> bool {
    spec.contains(":subgraph(") || spec.contains(":prefix(")
}

/// Parses a subgraph specification; `None` when `spec` names none.
///
/// # Errors
///
/// A malformed parameter list.
pub fn parse(spec: &str) -> Option<Result<Spec, String>> {
    let (i, method, marker) = match (spec.find(":subgraph("), spec.find(":prefix(")) {
        (Some(i), _) => (i, Method::Walk, ":subgraph("),
        (None, Some(i)) => (i, Method::Prefix, ":prefix("),
        (None, None) => return None,
    };
    let base = spec[..i].trim().to_owned();
    let rest = &spec[i + marker.len()..];
    let word = &marker[1..marker.len() - 1];
    Some((|| {
        let body = rest
            .trim_end()
            .strip_suffix(')')
            .ok_or_else(|| format!("graph.source={spec}: {word}( has no closing `)`"))?;
        let (pos, named) = crate::tasks::split_params(Some(body));
        if let Some(p) = pos.first() {
            return Err(format!(
                "graph.source={spec}: unexpected {word} parameter {p:?}"
            ));
        }
        for k in named.keys() {
            let known = match method {
                Method::Walk => matches!(k.as_str(), "n" | "seed" | "start" | "types"),
                Method::Prefix => k == "n",
            };
            if !known {
                return Err(format!("graph.source={spec}: unknown {word} parameter {k}"));
            }
        }
        if method == Method::Prefix && !base.starts_with("graphalytics:") {
            return Err(format!(
                "graph.source={spec}: a prefix is taken of a Graphalytics graph \
                 (graphalytics:<graph>:prefix(n=…)), whose reference outputs order it"
            ));
        }
        let n = named
            .get("n")
            .cloned()
            .ok_or_else(|| format!("graph.source={spec}: subgraph needs n=<count or property>"))?;
        let seed = match named.get("seed") {
            Some(v) => v
                .parse()
                .map_err(|e| format!("graph.source={spec}: seed: {e}"))?,
            None => 0,
        };
        let types = named.get("types").map(|t| {
            t.split(';')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        if base.is_empty() || base == "synthetic" {
            return Err(format!(
                "graph.source={spec}: a subgraph is taken of a prepared dataset"
            ));
        }
        Ok(Spec {
            base,
            method,
            n,
            seed,
            start: named.get("start").cloned(),
            types,
        })
    })())
}

impl Spec {
    /// `n` in `round` of `cfg`: the number, or the property it names.
    ///
    /// # Errors
    ///
    /// A missing property or a value that is not a count ≥ 1.
    pub fn n_in(&self, cfg: &crate::config::Config, round: usize) -> Result<u64, String> {
        let text = if self.n.chars().all(|c| c.is_ascii_digit()) {
            self.n.clone()
        } else {
            cfg.get_str_in(&self.n, round)
                .map(str::to_owned)
                .ok_or_else(|| format!("subgraph n={}: the property is not set", self.n))?
        };
        let n: u64 = text
            .trim()
            .parse()
            .map_err(|e| format!("subgraph n={} ({text:?}): {e}", self.n))?;
        if n == 0 {
            return Err(format!("subgraph n={}: must be at least 1", self.n));
        }
        Ok(n)
    }

    /// Whether `n` changes by round (a by-round property).
    #[must_use]
    pub fn n_by_round(&self, cfg: &crate::config::Config) -> bool {
        !self.n.chars().all(|c| c.is_ascii_digit()) && cfg.is_by_round(&self.n)
    }

    /// The name of the sample of `n` nodes: its load-digest key and its
    /// source name.
    #[must_use]
    pub fn name(&self, n: u64) -> String {
        if self.method == Method::Prefix {
            return format!("{}:prefix(n={n})", self.base);
        }
        let mut s = format!("{}:subgraph(n={n}, seed={}", self.base, self.seed);
        if let Some(st) = &self.start {
            s.push_str(&format!(", start={st}"));
        }
        if let Some(t) = &self.types {
            s.push_str(&format!(", types={}", t.join(";")));
        }
        s.push(')');
        s
    }
}

/// The source of `spec`: the dataset itself, or its subgraph sample, built
/// on first use in this run.
///
/// # Errors
///
/// A missing dataset, a malformed specification, or a sample that cannot
/// be built (fatal).
pub fn resolve(run: &PerfRunData, spec: &str) -> Result<GraphSource, TaskError> {
    let Some(parsed) = parse(spec) else {
        return GraphSource::open(run.datasets_dir(), spec);
    };
    let sp = parsed.map_err(TaskError::Fatal)?;
    let n = {
        let cfg = run.config();
        sp.n_in(&cfg, cfg.round()).map_err(TaskError::Fatal)?
    };
    let static_seed = run.static_seed()?;
    let name = sp.name(n);
    let key = format!("{name} static {static_seed:X}");
    if let Some(src) = run.ext().subgraphs().sources.get(&key)
        && src.dir.is_dir()
    {
        return Ok(src.clone());
    }
    let base = GraphSource::open(run.datasets_dir(), &sp.base)?;
    let dir = crate::tasks::ingest::inputs_dir(run)?.join(format!(
        "subgraph-{:016x}",
        crate::seeds::murmur3(key.as_bytes())
    ));
    let t0 = crate::probes::mono_ns();
    let seed = crate::seeds::stream_seed(
        static_seed,
        &format!("source/subgraph/{}/{}", sp.base, sp.seed),
    );
    let order = match sp.method {
        Method::Walk => None,
        Method::Prefix => Some(reference_orders(run, &sp.base)?),
    };
    let (src, sets) =
        build(&base, &sp, n, seed, &dir, &name, order.as_ref()).map_err(TaskError::Fatal)?;
    #[allow(clippy::cast_precision_loss)]
    let secs = (crate::probes::mono_ns() - t0) as f64 / 1e9;
    let checked = sets.as_ref().map_or_else(String::new, |p| {
        format!(
            "; reference outputs hold for {} BFS-prefix, {} SSSP-prefix and {} interior vertices",
            p.bfs.len(),
            p.sssp
                .as_ref()
                .map_or_else(|| "no".to_owned(), |s| s.len().to_string()),
            p.interior.len()
        )
    });
    run.log(&format!(
        "subgraph sample {name}: {} nodes, {} edges of {} nodes, {} edges ({secs:.3} s, unmeasured){checked}",
        src.nodes, src.edges, base.nodes, base.edges
    ));
    let mut built = run.ext().subgraphs();
    if let Some(old) = built.last_dir.replace(dir.clone())
        && old != dir
    {
        let _ = std::fs::remove_dir_all(old);
    }
    if let Some(sets) = sets {
        built.prefixes.insert(key.clone(), Arc::new(sets));
    }
    built.sources.insert(key, src.clone());
    Ok(src)
}

/// The vertices of the prefix sample `spec` whose reference outputs hold
/// (module documentation), building the sample if this run has not;
/// `None` when `spec` names no prefix.
///
/// # Errors
///
/// As [`resolve`].
pub fn prefix_sets(run: &PerfRunData, spec: &str) -> Result<Option<Arc<PrefixSets>>, TaskError> {
    let Some(parsed) = parse(spec) else {
        return Ok(None);
    };
    let sp = parsed.map_err(TaskError::Fatal)?;
    if sp.method != Method::Prefix {
        return Ok(None);
    }
    let n = {
        let cfg = run.config();
        sp.n_in(&cfg, cfg.round()).map_err(TaskError::Fatal)?
    };
    let key = format!("{} static {:X}", sp.name(n), run.static_seed()?);
    if let Some(p) = run.ext().subgraphs().prefixes.get(&key) {
        return Ok(Some(Arc::clone(p)));
    }
    resolve(run, spec)?;
    Ok(run.ext().subgraphs().prefixes.get(&key).cloned())
}

/// The reference orders of a Graphalytics graph: identifiers by (BFS depth,
/// identifier) and, when the graph lists `sssp`, by (SSSP distance,
/// identifier).
struct Orders {
    bfs: Vec<u64>,
    sssp: Option<Vec<u64>>,
}

/// Reads `<graph>-BFS` and `<graph>-SSSP` of `base` (`graphalytics:<graph>`)
/// from the extracted archive.
fn reference_orders(run: &PerfRunData, base: &str) -> Result<Orders, TaskError> {
    let graph = base.strip_prefix("graphalytics:").unwrap_or(base).trim();
    let dir = crate::workloads::graphalytics::graph_dir(run.datasets_dir(), graph)?;
    let props = std::fs::read_to_string(dir.join(format!("{graph}.properties")))
        .map_err(|e| TaskError::Fatal(format!("{graph}.properties: {e}")))?;
    let lists_sssp = props.lines().any(|l| {
        l.split_once('=').is_some_and(|(k, v)| {
            k.trim() == format!("graph.{graph}.algorithms")
                && v.split(',').any(|a| a.trim().eq_ignore_ascii_case("sssp"))
        })
    });
    let read = |suffix: &str| -> Result<Vec<u64>, TaskError> {
        let p = dir.join(format!("{graph}-{suffix}"));
        let text = std::fs::read_to_string(&p)
            .map_err(|e| TaskError::Fatal(format!("{}: {e}", p.display())))?;
        let rows = parse_reference(&text)
            .map_err(|e| TaskError::Fatal(format!("{}: {e}", p.display())))?;
        Ok(prefix_order(rows))
    };
    Ok(Orders {
        bfs: read("BFS")?,
        sssp: if lists_sssp {
            Some(read("SSSP")?)
        } else {
            None
        },
    })
}

/// The `<vertex> <value>` lines of a reference output; `infinity` is
/// `f64::INFINITY` (BFS's unreachable `9223372036854775807` stays the
/// largest value).
fn parse_reference(text: &str) -> Result<Vec<(u64, f64)>, String> {
    let mut rows = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut it = line.split_ascii_whitespace();
        let (Some(v), Some(x)) = (it.next(), it.next()) else {
            if line.trim().is_empty() {
                continue;
            }
            return Err(format!("line {}: not `<vertex> <value>`", i + 1));
        };
        let v: u64 = v
            .parse()
            .map_err(|e| format!("line {}: vertex: {e}", i + 1))?;
        let x = if x == "infinity" {
            f64::INFINITY
        } else {
            x.parse::<f64>()
                .map_err(|e| format!("line {}: value: {e}", i + 1))?
        };
        rows.push((v, x));
    }
    Ok(rows)
}

/// The vertices of `rows` ordered by (value, identifier).
#[must_use]
pub fn prefix_order(mut rows: Vec<(u64, f64)>) -> Vec<u64> {
    rows.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    rows.into_iter().map(|r| r.0).collect()
}

/// The first `n` of `bfs` and, when given, the first `n` of `sssp`.
#[must_use]
pub fn prefix_vertices(
    bfs: &[u64],
    sssp: Option<&[u64]>,
    n: usize,
) -> (BTreeSet<u64>, Option<BTreeSet<u64>>) {
    let take = |o: &[u64]| o.iter().take(n).copied().collect::<BTreeSet<u64>>();
    (take(bfs), sssp.map(take))
}

/// The size (nodes + edges) of the sample of `graph.source` in round `r`,
/// when it was built in this run and its `n` changes by round; `None`
/// otherwise (the growth fit, [`crate::attrib`]).
#[must_use]
pub fn size_in_round(run: &PerfRunData, cfg: &crate::config::Config, r: usize) -> Option<f64> {
    let spec = super::scale::source_in(cfg, r).ok().flatten()?;
    let sp = parse(&spec)?.ok()?;
    if !sp.n_by_round(cfg) && !cfg.is_by_round("graph.source") {
        return None;
    }
    let n = sp.n_in(cfg, r).ok()?;
    let static_seed = run.static_seed().ok()?;
    let key = format!("{} static {static_seed:X}", sp.name(n));
    let built = run.ext().subgraphs();
    let src = built.sources.get(&key)?;
    #[allow(clippy::cast_precision_loss)]
    Some((src.nodes + src.edges) as f64)
}

/// A node identifier within its ID space.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Id {
    Int(u16, i64),
    Text(u16, Box<str>),
}

/// Node identifiers by ID space, numbered in table order.
struct Nodes {
    integer: bool,
    spaces: Vec<String>,
    index: HashMap<Id, u32>,
    count: u32,
}

impl Nodes {
    fn space(&mut self, s: &str) -> u16 {
        match self.spaces.iter().position(|x| x == s) {
            Some(i) => u16::try_from(i).unwrap_or(u16::MAX),
            None => {
                self.spaces.push(s.to_owned());
                u16::try_from(self.spaces.len() - 1).unwrap_or(u16::MAX)
            }
        }
    }

    fn id(&self, space: u16, text: &str) -> Result<Id, String> {
        if self.integer {
            Ok(Id::Int(
                space,
                text.trim()
                    .parse()
                    .map_err(|e| format!("ID {text:?}: {e}"))?,
            ))
        } else {
            Ok(Id::Text(space, text.into()))
        }
    }

    fn get(&self, space: u16, text: &str) -> Option<u32> {
        self.id(space, text)
            .ok()
            .and_then(|i| self.index.get(&i).copied())
    }
}

/// The ID space of a header field's type (`:ID(space)`, `:START_ID(space)`).
fn space_of(rest: &str) -> String {
    rest.strip_prefix('(')
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or("")
        .to_owned()
}

/// The type part of a header field (`name:TYPE` → `TYPE`).
fn field_type(field: &str) -> &str {
    field.find(':').map_or("", |i| &field[i + 1..])
}

/// The columns of an edge table: start, end, the optional `:TYPE`, with
/// their ID spaces.
struct EdgeCols {
    start: (usize, String),
    end: (usize, String),
    ty: Option<usize>,
}

fn edge_cols(t: &Table) -> Result<EdgeCols, String> {
    let mut start = None;
    let mut end = None;
    let mut ty = None;
    for (i, f) in t.header.iter().enumerate() {
        let k = field_type(f);
        if let Some(r) = k.strip_prefix("START_ID") {
            start = Some((i, space_of(r)));
        } else if let Some(r) = k.strip_prefix("END_ID") {
            end = Some((i, space_of(r)));
        } else if k == "TYPE" {
            ty = Some(i);
        }
    }
    Ok(EdgeCols {
        start: start.ok_or_else(|| format!("{}: no :START_ID column", t.file))?,
        end: end.ok_or_else(|| format!("{}: no :END_ID column", t.file))?,
        ty,
    })
}

fn reader(dir: &std::path::Path, t: &Table) -> Result<csv::Reader<std::fs::File>, String> {
    let p = dir.join(&t.file);
    csv::ReaderBuilder::new()
        .has_headers(true)
        .from_path(&p)
        .map_err(|e| format!("open {}: {e}", p.display()))
}

/// Calls `f(start, end)` for every edge of `src` the sample may keep: its
/// type passes `types`, and both ends are known nodes.
fn for_each_edge(
    src: &GraphSource,
    nodes: &Nodes,
    types: Option<&[String]>,
    mut f: impl FnMut(u32, u32),
) -> Result<(), String> {
    for t in src.tables.iter().filter(|t| t.rows > 0) {
        let TableKind::Edges(default_ty) = &t.kind else {
            continue;
        };
        let cols = edge_cols(t)?;
        let ss = nodes.spaces.iter().position(|x| *x == cols.start.1);
        let es = nodes.spaces.iter().position(|x| *x == cols.end.1);
        let (Some(ss), Some(es)) = (ss, es) else {
            continue;
        };
        let (ss, es) = (
            u16::try_from(ss).unwrap_or(u16::MAX),
            u16::try_from(es).unwrap_or(u16::MAX),
        );
        let mut r = reader(&src.dir, t)?;
        let mut rec = csv::StringRecord::new();
        while r
            .read_record(&mut rec)
            .map_err(|e| format!("read {}: {e}", t.file))?
        {
            if let Some(types) = types {
                let ty = cols
                    .ty
                    .and_then(|i| rec.get(i))
                    .filter(|x| !x.is_empty())
                    .unwrap_or(default_ty);
                if !types.iter().any(|x| x == ty) {
                    continue;
                }
            }
            let (Some(a), Some(b)) = (
                rec.get(cols.start.0).and_then(|x| nodes.get(ss, x)),
                rec.get(cols.end.0).and_then(|x| nodes.get(es, x)),
            ) else {
                continue;
            };
            f(a, b);
        }
    }
    Ok(())
}

/// A prefix's BFS-prefix and SSSP-prefix vertices, and every chosen
/// vertex with its node number.
type Chosen = (BTreeSet<u64>, Option<BTreeSet<u64>>, Vec<(u64, u32)>);

/// Builds the sample of `n` nodes of `src` with generator seed `seed` into
/// `dir` (module documentation).
fn build(
    src: &GraphSource,
    sp: &Spec,
    n: u64,
    seed: u64,
    dir: &std::path::Path,
    name: &str,
    order: Option<&Orders>,
) -> Result<(GraphSource, Option<PrefixSets>), String> {
    // Nodes, numbered in table order.
    let mut nodes = Nodes {
        integer: src.integer_ids,
        spaces: Vec::new(),
        index: HashMap::new(),
        count: 0,
    };
    for t in src.tables.iter().filter(|t| t.rows > 0) {
        if !matches!(t.kind, TableKind::Nodes(_)) {
            continue;
        }
        let Some((col, space)) = t
            .header
            .iter()
            .enumerate()
            .find_map(|(i, f)| field_type(f).strip_prefix("ID").map(|r| (i, space_of(r))))
        else {
            return Err(format!("{}: no :ID column", t.file));
        };
        let sp_ix = nodes.space(&space);
        let mut r = reader(&src.dir, t)?;
        let mut rec = csv::StringRecord::new();
        while r
            .read_record(&mut rec)
            .map_err(|e| format!("read {}: {e}", t.file))?
        {
            let text = rec.get(col).unwrap_or("");
            let id = nodes.id(sp_ix, text)?;
            if !nodes.index.contains_key(&id) {
                nodes.index.insert(id, nodes.count);
                nodes.count = nodes
                    .count
                    .checked_add(1)
                    .ok_or("more than 2^32 nodes: not supported by the sampler")?;
            }
        }
    }
    let count = nodes.count as usize;
    let types = sp.types.as_deref();
    let mut visited = vec![false; count];
    let mut taken = 0usize;
    // For a prefix: the chosen vertices, and per node its edges in the
    // dataset and in the sample (the interior test).
    let mut prefix: Option<Chosen> = None;
    if let Some(o) = order {
        let (bfs, sssp) = prefix_vertices(
            &o.bfs,
            o.sssp.as_deref(),
            usize::try_from(n).unwrap_or(usize::MAX),
        );
        let mut chosen = Vec::with_capacity(bfs.len());
        for &id in bfs.iter().chain(sssp.iter().flatten()) {
            let text = id.to_string();
            let v = (0..nodes.spaces.len())
                .find_map(|s| nodes.get(u16::try_from(s).unwrap_or(u16::MAX), &text))
                .ok_or_else(|| {
                    format!("{name}: reference vertex {id} is not a node of the dataset")
                })?;
            if !visited[v as usize] {
                visited[v as usize] = true;
                taken += 1;
                chosen.push((id, v));
            }
        }
        prefix = Some((bfs, sssp, chosen));
    } else {
        // Adjacency in both directions (CSR): degrees, then the neighbours.
        let mut offsets = vec![0u64; count + 1];
        for_each_edge(src, &nodes, types, |a, b| {
            offsets[a as usize + 1] += 1;
            offsets[b as usize + 1] += 1;
        })?;
        for i in 0..count {
            offsets[i + 1] += offsets[i];
        }
        let total = usize::try_from(offsets[count]).map_err(|e| format!("adjacency: {e}"))?;
        let mut adj = vec![0u32; total];
        let mut fill: Vec<u64> = offsets[..count].to_vec();
        for_each_edge(src, &nodes, types, |a, b| {
            adj[fill[a as usize] as usize] = b;
            fill[a as usize] += 1;
            adj[fill[b as usize] as usize] = a;
            fill[b as usize] += 1;
        })?;
        drop(fill);
        let deg = |v: u32| offsets[v as usize + 1] - offsets[v as usize];
        // Candidates: every node, or the endpoints of the kept types.
        let candidates: Vec<u32> = (0..nodes.count)
            .filter(|&v| types.is_none() || deg(v) > 0)
            .collect();
        if candidates.is_empty() {
            return Err(format!("{name}: the dataset has no node to sample"));
        }
        let target = usize::try_from(n)
            .unwrap_or(usize::MAX)
            .min(candidates.len());
        if target == candidates.len() {
            for &v in &candidates {
                visited[v as usize] = true;
            }
            taken = target;
        } else {
            let mut rng = ChaCha8Rng::seed_from_u64(seed);
            let mut start = match &sp.start {
                Some(text) => {
                    let found: Vec<u32> = (0..nodes.spaces.len())
                        .filter_map(|s| nodes.get(u16::try_from(s).unwrap_or(u16::MAX), text))
                        .collect();
                    match found.as_slice() {
                        [v] => *v,
                        [] => return Err(format!("{name}: no node has the identifier {text}")),
                        _ => {
                            return Err(format!(
                                "{name}: the identifier {text} names a node in several ID spaces"
                            ));
                        }
                    }
                }
                None => candidates[rng.random_range(0..candidates.len())],
            };
            let budget = STEPS_PER_NODE.saturating_mul(n);
            let mark = |v: u32, visited: &mut [bool], taken: &mut usize| {
                if !visited[v as usize] {
                    visited[v as usize] = true;
                    *taken += 1;
                }
            };
            mark(start, &mut visited, &mut taken);
            let mut cur = start;
            let mut steps = 0u64;
            while taken < target {
                if steps >= budget {
                    // Another start: an unvisited candidate drawn by the seed,
                    // found from a random offset.
                    let off = rng.random_range(0..candidates.len());
                    let next = (0..candidates.len())
                        .map(|i| candidates[(off + i) % candidates.len()])
                        .find(|&v| !visited[v as usize])
                        .ok_or("no unvisited node left")?;
                    start = next;
                    cur = next;
                    steps = 0;
                    mark(start, &mut visited, &mut taken);
                    continue;
                }
                steps += 1;
                let d = deg(cur);
                if d == 0 || rng.random::<f64>() < FLY_BACK {
                    cur = start;
                    continue;
                }
                let k = offsets[cur as usize] + rng.random_range(0..d);
                cur = adj[usize::try_from(k).map_err(|e| format!("adjacency: {e}"))?];
                mark(cur, &mut visited, &mut taken);
            }
        }
        drop(adj);
    }
    // Per node, its edges in the dataset and in the sample: equal for an
    // interior vertex of a prefix.
    let (mut deg_all, mut deg_in) = if prefix.is_some() {
        (vec![0u64; count], vec![0u64; count])
    } else {
        (Vec::new(), Vec::new())
    };
    // The induced subgraph, written as the dataset's files.
    if dir.exists() {
        let _ = std::fs::remove_dir_all(dir);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let mut tables = Vec::new();
    for t in &src.tables {
        if t.rows == 0 {
            tables.push(t.clone());
            continue;
        }
        let mut r = reader(&src.dir, t)?;
        let out = dir.join(&t.file);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut w =
            csv::Writer::from_path(&out).map_err(|e| format!("write {}: {e}", out.display()))?;
        let headers = r
            .headers()
            .map_err(|e| format!("read {}: {e}", t.file))?
            .clone();
        w.write_record(&headers)
            .map_err(|e| format!("write {}: {e}", out.display()))?;
        let mut kept = 0u64;
        let mut rec = csv::StringRecord::new();
        match &t.kind {
            TableKind::Nodes(_) => {
                let (col, space) = t
                    .header
                    .iter()
                    .enumerate()
                    .find_map(|(i, f)| field_type(f).strip_prefix("ID").map(|r| (i, space_of(r))))
                    .ok_or_else(|| format!("{}: no :ID column", t.file))?;
                let s = nodes.spaces.iter().position(|x| *x == space).unwrap_or(0);
                let s = u16::try_from(s).unwrap_or(u16::MAX);
                while r
                    .read_record(&mut rec)
                    .map_err(|e| format!("read {}: {e}", t.file))?
                {
                    if rec
                        .get(col)
                        .and_then(|x| nodes.get(s, x))
                        .is_some_and(|v| visited[v as usize])
                    {
                        w.write_record(&rec)
                            .map_err(|e| format!("write {}: {e}", out.display()))?;
                        kept += 1;
                    }
                }
            }
            TableKind::Edges(default_ty) => {
                let cols = edge_cols(t)?;
                let pos = |sp: &str| {
                    nodes
                        .spaces
                        .iter()
                        .position(|x| x == sp)
                        .and_then(|i| u16::try_from(i).ok())
                };
                let (ss, es) = (pos(&cols.start.1), pos(&cols.end.1));
                while r
                    .read_record(&mut rec)
                    .map_err(|e| format!("read {}: {e}", t.file))?
                {
                    if let Some(types) = types {
                        let ty = cols
                            .ty
                            .and_then(|i| rec.get(i))
                            .filter(|x| !x.is_empty())
                            .unwrap_or(default_ty);
                        if !types.iter().any(|x| x == ty) {
                            continue;
                        }
                    }
                    let end = |space: Option<u16>, col: usize| {
                        space.and_then(|s| rec.get(col).and_then(|x| nodes.get(s, x)))
                    };
                    let (a, b) = (end(ss, cols.start.0), end(es, cols.end.0));
                    let ia = a.is_some_and(|v| visited[v as usize]);
                    let ib = b.is_some_and(|v| visited[v as usize]);
                    if !deg_all.is_empty()
                        && let (Some(a), Some(b)) = (a, b)
                    {
                        for (v, inside) in [(a, ia), (b, ib)] {
                            if inside {
                                deg_all[v as usize] += 1;
                                if ia && ib {
                                    deg_in[v as usize] += 1;
                                }
                            }
                        }
                    }
                    if ia && ib {
                        w.write_record(&rec)
                            .map_err(|e| format!("write {}: {e}", out.display()))?;
                        kept += 1;
                    }
                }
            }
        }
        w.flush()
            .map_err(|e| format!("write {}: {e}", out.display()))?;
        let mut nt = t.clone();
        nt.rows = kept;
        tables.push(nt);
    }
    let count_of = |want_nodes: bool| {
        tables
            .iter()
            .filter(|t| matches!(t.kind, TableKind::Nodes(_)) == want_nodes)
            .map(|t| t.rows)
            .sum()
    };
    let (n_nodes, n_edges) = (count_of(true), count_of(false));
    if n_nodes != taken as u64 {
        return Err(format!(
            "{name}: {taken} nodes sampled but {n_nodes} node rows written (a node in several \
             tables?)"
        ));
    }
    let sets = prefix.map(|(bfs, sssp, chosen)| PrefixSets {
        bfs,
        sssp,
        interior: chosen
            .iter()
            .filter(|(_, v)| deg_all[*v as usize] == deg_in[*v as usize])
            .map(|(id, _)| *id)
            .collect(),
        all: chosen.iter().map(|(id, _)| *id).collect(),
    });
    Ok((
        GraphSource {
            name: name.to_owned(),
            dir: dir.to_path_buf(),
            integer_ids: src.integer_ids,
            tables,
            nodes: n_nodes,
            edges: n_edges,
            // The dataset's parameter file belongs to the whole dataset.
            params: None,
        },
        sets,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, VecDeque};

    /// A small graph: vertex ids, and edges with positive integer weights
    /// (integers keep the distance sums exact).
    struct G {
        directed: bool,
        vertices: Vec<u64>,
        edges: Vec<(u64, u64, u64)>,
    }

    impl G {
        /// The out-neighbours (directed) or neighbours (undirected) with
        /// the edge weight.
        fn adj(&self, keep: &BTreeSet<u64>) -> BTreeMap<u64, Vec<(u64, u64)>> {
            let mut a: BTreeMap<u64, Vec<(u64, u64)>> =
                keep.iter().map(|v| (*v, Vec::new())).collect();
            for &(u, v, w) in &self.edges {
                if keep.contains(&u) && keep.contains(&v) {
                    a.entry(u).or_default().push((v, w));
                    if !self.directed {
                        a.entry(v).or_default().push((u, w));
                    }
                }
            }
            a
        }

        /// BFS depths from `s` over the vertices of `keep`; unreachable is
        /// `u64::MAX`.
        fn bfs(&self, keep: &BTreeSet<u64>, s: u64) -> BTreeMap<u64, u64> {
            let a = self.adj(keep);
            let mut d: BTreeMap<u64, u64> = keep.iter().map(|v| (*v, u64::MAX)).collect();
            d.insert(s, 0);
            let mut q = VecDeque::from([s]);
            while let Some(u) = q.pop_front() {
                for &(v, _) in &a[&u] {
                    if d[&v] == u64::MAX {
                        d.insert(v, d[&u] + 1);
                        q.push_back(v);
                    }
                }
            }
            d
        }

        /// Dijkstra distances from `s`; unreachable is `u64::MAX`.
        fn sssp(&self, keep: &BTreeSet<u64>, s: u64) -> BTreeMap<u64, u64> {
            let a = self.adj(keep);
            let mut d: BTreeMap<u64, u64> = keep.iter().map(|v| (*v, u64::MAX)).collect();
            d.insert(s, 0);
            let mut heap = std::collections::BinaryHeap::from([std::cmp::Reverse((0u64, s))]);
            while let Some(std::cmp::Reverse((du, u))) = heap.pop() {
                if du > d[&u] {
                    continue;
                }
                for &(v, w) in &a[&u] {
                    let nd = du + w;
                    if nd < d[&v] {
                        d.insert(v, nd);
                        heap.push(std::cmp::Reverse((nd, v)));
                    }
                }
            }
            d
        }

        /// Graphalytics LCC (`definition.tex`): the neighbours of v in
        /// either direction, and the edges among them, over the edges
        /// between them divided by |N|·(|N| − 1) (directed edges counted
        /// once, undirected ones in both directions).
        fn lcc(&self, keep: &BTreeSet<u64>) -> BTreeMap<u64, (u64, u64)> {
            let inside: Vec<(u64, u64)> = self
                .edges
                .iter()
                .filter(|(u, v, _)| keep.contains(u) && keep.contains(v) && u != v)
                .flat_map(|&(u, v, _)| {
                    if self.directed {
                        vec![(u, v)]
                    } else {
                        vec![(u, v), (v, u)]
                    }
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut nb: BTreeMap<u64, BTreeSet<u64>> =
                keep.iter().map(|v| (*v, BTreeSet::new())).collect();
            for &(u, v) in &inside {
                nb.get_mut(&u).expect("kept").insert(v);
                nb.get_mut(&v).expect("kept").insert(u);
            }
            nb.iter()
                .map(|(v, n)| {
                    let links = inside
                        .iter()
                        .filter(|(a, b)| n.contains(a) && n.contains(b))
                        .count() as u64;
                    let k = n.len() as u64;
                    (*v, (links, k * k.saturating_sub(1)))
                })
                .collect()
        }
    }

    /// The interior as the sampler defines it: every edge of the vertex in
    /// the graph is in the sample.
    fn interior(g: &G, keep: &BTreeSet<u64>) -> BTreeSet<u64> {
        keep.iter()
            .copied()
            .filter(|v| {
                g.edges
                    .iter()
                    .filter(|(a, b, _)| a == v || b == v)
                    .all(|(a, b, _)| keep.contains(a) && keep.contains(b))
            })
            .collect()
    }

    fn random_graph(rng: &mut ChaCha8Rng, directed: bool) -> G {
        let n = rng.random_range(2..40u64);
        // Sparse identifiers, so that identifier order is not BFS order.
        let vertices: Vec<u64> = (0..n).map(|i| i * 7 + rng.random_range(0..7u64)).collect();
        let m = rng.random_range(0..(n * 3));
        let mut seen = BTreeSet::new();
        let mut edges = Vec::new();
        for _ in 0..m {
            let a = vertices[rng.random_range(0..vertices.len())];
            let b = vertices[rng.random_range(0..vertices.len())];
            let key = if directed {
                (a, b)
            } else {
                (a.min(b), a.max(b))
            };
            if a != b && seen.insert(key) {
                edges.push((a, b, rng.random_range(1..10u64)));
            }
        }
        G {
            directed,
            vertices,
            edges,
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn as_rows(m: &BTreeMap<u64, u64>) -> Vec<(u64, f64)> {
        m.iter()
            .map(|(v, d)| {
                (
                    *v,
                    if *d == u64::MAX {
                        f64::INFINITY
                    } else {
                        *d as f64
                    },
                )
            })
            .collect()
    }

    /// rmp #211: on the subgraph induced by a BFS-closed (and SSSP-closed)
    /// prefix, the reference BFS depths of the BFS-prefix vertices, the
    /// SSSP distances of the SSSP-prefix vertices and the LCC of the
    /// interior vertices equal those of the whole graph; and the claim is
    /// not vacuous: vertices outside those sets do differ.
    #[test]
    fn prefix_keeps_the_reference_outputs_it_claims() {
        let mut rng = ChaCha8Rng::seed_from_u64(0x211);
        let (mut checked, mut differ_outside) = (0u64, 0u64);
        for round in 0..300 {
            let g = random_graph(&mut rng, round % 2 == 0);
            let all: BTreeSet<u64> = g.vertices.iter().copied().collect();
            let s = g.vertices[rng.random_range(0..g.vertices.len())];
            let (bfs, sssp, lcc) = (g.bfs(&all, s), g.sssp(&all, s), g.lcc(&all));
            let bfs_order = prefix_order(as_rows(&bfs));
            let sssp_order = prefix_order(as_rows(&sssp));
            for n in 1..=g.vertices.len() {
                let (pb, ps) = prefix_vertices(&bfs_order, Some(&sssp_order), n);
                let ps = ps.expect("given");
                let keep: BTreeSet<u64> = pb.union(&ps).copied().collect();
                let (sb, ss, sl) = (g.bfs(&keep, s), g.sssp(&keep, s), g.lcc(&keep));
                for v in &pb {
                    assert_eq!(sb[v], bfs[v], "BFS of {v}, n {n}, round {round}");
                    checked += 1;
                }
                for v in &ps {
                    assert_eq!(ss[v], sssp[v], "SSSP of {v}, n {n}, round {round}");
                    checked += 1;
                }
                let inner = interior(&g, &keep);
                for v in &inner {
                    assert_eq!(sl[v], lcc[v], "LCC of {v}, n {n}, round {round}");
                    checked += 1;
                }
                differ_outside += keep
                    .iter()
                    .filter(|v| {
                        (!pb.contains(v) && sb[v] != bfs[v])
                            || (!ps.contains(v) && ss[v] != sssp[v])
                            || (!inner.contains(v) && sl[v] != lcc[v])
                    })
                    .count() as u64;
            }
        }
        assert!(checked > 10_000, "checked {checked}");
        assert!(
            differ_outside > 100,
            "differences outside the sets {differ_outside}"
        );
    }

    #[test]
    fn prefix_specs_parse_and_name_their_samples() {
        let sp = parse("graphalytics:kgs:prefix(n=sizes.kgs)")
            .expect("a sample")
            .expect("valid");
        assert_eq!(sp.method, Method::Prefix);
        assert_eq!(sp.base, "graphalytics:kgs");
        assert_eq!(sp.name(25_000), "graphalytics:kgs:prefix(n=25000)");
        assert!(is_subgraph("graphalytics:kgs:prefix(n=10)"));
        for bad in [
            "graphalytics:kgs:prefix(n=10, seed=1)",
            "snb:quick:prefix(n=10)",
            "graphalytics:kgs:prefix(n=10",
        ] {
            assert!(parse(bad).expect("a sample").is_err(), "{bad}");
        }
        assert_eq!(
            prefix_order(vec![(5, 1.0), (3, f64::INFINITY), (9, 0.0), (1, 1.0)]),
            vec![9, 1, 5, 3]
        );
    }
}

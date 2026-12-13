//! Seeded subgraph samples of a dataset (TS-30 Benchmark framework,
//! Feeds; rmp #207): `graph.source=<dataset>[:<part>]:subgraph(n=…,
//! seed=…[, start=…][, types=…])`, the subgraph induced by `n` nodes of the
//! dataset chosen by a seeded random walk, so that a super-linear entry is
//! measured over real-data graphs of growing size (#128's input rules).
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

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::graph_source::{GraphSource, Table, TableKind};
use crate::run::PerfRunData;
use crate::task::TaskError;

/// The restart probability of the walk (the paper's c, §3.3.3).
pub const FLY_BACK: f64 = 0.15;

/// The step budget of one start, in multiples of `n` (the paper's 100 · n).
pub const STEPS_PER_NODE: u64 = 100;

/// The samples of a run: by cache key, the source; and the directory of
/// the last one.
#[derive(Debug, Default)]
pub struct Built {
    sources: BTreeMap<String, GraphSource>,
    last_dir: Option<PathBuf>,
}

/// A parsed subgraph specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The dataset specification before `:subgraph(`.
    pub base: String,
    /// `n` as written: a number or a property name.
    pub n: String,
    /// `seed`.
    pub seed: u64,
    /// `start`.
    pub start: Option<String>,
    /// `types`.
    pub types: Option<Vec<String>>,
}

/// Whether `spec` names a subgraph sample.
#[must_use]
pub fn is_subgraph(spec: &str) -> bool {
    spec.contains(":subgraph(")
}

/// Parses a subgraph specification; `None` when `spec` names none.
///
/// # Errors
///
/// A malformed parameter list.
pub fn parse(spec: &str) -> Option<Result<Spec, String>> {
    let i = spec.find(":subgraph(")?;
    let base = spec[..i].trim().to_owned();
    let rest = &spec[i + ":subgraph(".len()..];
    Some((|| {
        let body = rest
            .trim_end()
            .strip_suffix(')')
            .ok_or_else(|| format!("graph.source={spec}: subgraph( has no closing `)`"))?;
        let (pos, named) = crate::tasks::split_params(Some(body));
        if let Some(p) = pos.first() {
            return Err(format!(
                "graph.source={spec}: unexpected subgraph parameter {p:?}"
            ));
        }
        for k in named.keys() {
            if !matches!(k.as_str(), "n" | "seed" | "start" | "types") {
                return Err(format!(
                    "graph.source={spec}: unknown subgraph parameter {k}"
                ));
            }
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
    let src = build(&base, &sp, n, seed, &dir, &name).map_err(TaskError::Fatal)?;
    #[allow(clippy::cast_precision_loss)]
    let secs = (crate::probes::mono_ns() - t0) as f64 / 1e9;
    run.log(&format!(
        "subgraph sample {name}: {} nodes, {} edges of {} nodes, {} edges ({secs:.3} s, unmeasured)",
        src.nodes, src.edges, base.nodes, base.edges
    ));
    let mut built = run.ext().subgraphs();
    if let Some(old) = built.last_dir.replace(dir.clone())
        && old != dir
    {
        let _ = std::fs::remove_dir_all(old);
    }
    built.sources.insert(key, src.clone());
    Ok(src)
}

/// The size (nodes + edges) of the sample of `graph.source` in round `r`,
/// when it was built in this run and its `n` changes by round; `None`
/// otherwise (the growth fit, [`crate::attrib`]).
#[must_use]
pub fn size_in_round(run: &PerfRunData, cfg: &crate::config::Config, r: usize) -> Option<f64> {
    let spec = cfg.get_str_in("graph.source", r)?;
    let sp = parse(spec)?.ok()?;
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

/// Builds the sample of `n` nodes of `src` with generator seed `seed` into
/// `dir` (module documentation).
fn build(
    src: &GraphSource,
    sp: &Spec,
    n: u64,
    seed: u64,
    dir: &std::path::Path,
    name: &str,
) -> Result<GraphSource, String> {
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
    let mut visited = vec![false; count];
    let mut taken = 0usize;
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
                    let inside = |space: Option<u16>, col: usize| {
                        space
                            .and_then(|s| rec.get(col).and_then(|x| nodes.get(s, x)))
                            .is_some_and(|v| visited[v as usize])
                    };
                    if inside(ss, cols.start.0) && inside(es, cols.end.0) {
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
    Ok(GraphSource {
        name: name.to_owned(),
        dir: dir.to_path_buf(),
        integer_ids: src.integer_ids,
        tables,
        nodes: n_nodes,
        edges: n_edges,
        // The dataset's parameter file belongs to the whole dataset.
        params: None,
    })
}

//! The similarity family (rmp #65): ALG-105 node similarity and ALG-106
//! K-nearest neighbours, each with its filtered procedures. The GDS
//! functions ALG-107 and ALG-112 to ALG-117 are in [`super::functions`].
//!
//! **ALG-105** follows GDS 2026.09.0, its oracle (GDS @ `417d7ecf973d`
//! `similarity/nodesim/NodeSimilarity.java`, `VectorComputer.java`,
//! `algo-params/.../nodesim/*SimilarityComputer.java`,
//! `core/.../similarity/OverlapSimilarity.java`, `NodeSimilarityBaseConfig`;
//! GPL: studied, not copied):
//!
//! * A node's vector is the sorted, distinct targets of its outgoing edges
//!   in the run's orientation, without itself, with the weight of the
//!   parallel edge of lowest element identifier when weighted; its
//!   degree, for `degreeCutoff` and `upperDegreeCutoff`, is its length
//!   (GDS `NodeSimilarity.java` `DegreeComputer`).
//! * Jaccard `|A ∩ B| / |A ∪ B|` (weighted: `Σ min / Σ max`), overlap
//!   `|A ∩ B| / min(|A|, |B|)` (weighted: `Σ min / min(Σ A, Σ B)`), cosine
//!   `|A ∩ B| / √(|A| |B|)` (weighted: the cosine of the weight vectors).
//!   A similarity below `similarityCutoff` is dropped, and so is that of
//!   a pair with a missing weight (NaN), as in GDS (rmp #483).
//! * Each source keeps its `topK` most similar targets, or its `bottomK`
//!   least similar when `bottomK` is given (both given: 22N11); then
//!   `topN` (or `bottomN`) keeps the most (least) similar pairs overall
//!   when it is not 0. Ties go to the lower target index, then the lower
//!   source index. `useComponents` compares only nodes of one weakly
//!   connected component. The filtered procedures restrict sources and
//!   targets to a label or a list of nodes.
//! * Rows come by source in index order, each source's targets from the
//!   most to the least similar (topN: the pairs in that order).
//!
//! **ALG-106** is a parity entry (TS-25): NN-descent as MAGE writes it
//! (MAGE @ `c72636014a8b` `cpp/knn_module/algorithms/knn.hpp`
//! `CalculateKNN`, `UpdateNN`; Apache-2.0, ported), with GDS's keys and
//! metrics (`similarity/knn/metrics/*`, studied): a float property is
//! compared by `1 / (1 + |a − b|)`, a list by `COSINE` (`(cos + 1) / 2`),
//! `EUCLIDEAN` (`1 / (1 + d)`), `PEARSON` (`(r + 1) / 2`), `JACCARD` or
//! `OVERLAP` of its values; several properties by the mean of their
//! similarities. Changed from MAGE, which shares one generator between
//! OpenMP threads and keeps its reverse lists across iterations, so that
//! every run is deterministic:
//!
//! * Each round splits every node's list into old and sampled new
//!   neighbours with its block generator, builds the reverse lists in node
//!   order, then draws by blocks what each node joins ([`Join`]).
//! * The pairs of the joins are compared in segments of a bounded number,
//!   one per worker at a time, each a list of similarities in generation
//!   order. The proposals are applied to the neighbour lists in block
//!   order, then generation order (the candidate merge order), before the
//!   next segments are compared, so their memory does not depend on `topK`
//!   (rmp #418); a list keeps the `topK` best by similarity, ties to the
//!   lower index.
//! * `randomJoins` random candidates per node and round, and the initial
//!   samples (`UNIFORM`, or `RANDOMWALK`: the distinct nodes of a random
//!   walk from the node, topped up uniformly), are drawn from the block
//!   generator. `perturbationRate` is the probability that a proposal of
//!   the same similarity as a full list's worst replaces it (GDS
//!   `NeighborList.add`:107-115; `knn-specific-algo-config.adoc:21`),
//!   drawn from the generator of stream `blocks`, applied in the same
//!   order.
//! * Past [`most_draws`] `randomJoins`, each node proposes every target once
//!   instead of drawing (rmp #418).
//! * The run stops when a round makes fewer than `deltaThreshold × topK ×
//!   n` updates, or after `maxIterations` rounds.
//!
//! **Origin.** The NN-descent loop is a port of MAGE @ `c72636014a8b`
//! (<https://github.com/memgraph/mage>, Apache-2.0, see `LICENSE-APACHE`;
//! Memgraph Ltd., no copyright line in the file),
//! `cpp/knn_module/algorithms/knn.hpp`, modified
//! as above (Apache-2.0 §4(b)).

use std::sync::{Mutex, PoisonError};

use rand::RngExt;

use super::config::{Def, Key, REL_WRITE, Ty};
use super::derived::Derived;
use super::kernels::node_index;
use super::projection::{DiskProjection, Ix, RunCsr, with_projection};
use super::sched::{Pace, Sched, rng};
use super::{Entry, OutRows, Output, Run, WriteKind};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::array::Equal;
use crate::types::Value;

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

/// The stream columns of a similarity.
const SIMILARITY_ROWS: &[&str] = &["node1", "node2", "similarity"];

/// The keys of a similarity write mode.
const SIMILARITY_WRITE_KEYS: &[Key] = &[
    REL_WRITE[0],
    Key::new(super::config::WRITE_PROPERTY, Ty::Str, Def::Required),
];

const UNIT: Ty = Ty::Float {
    min: 0.0,
    max: 1.0,
    max_open: false,
};

/// The keys of ALG-105.
const NODE_SIMILARITY_KEYS: &[Key] = &[
    Key::new("topK", Ty::Int { min: 1 }, Def::Int(10)),
    Key::new("bottomK", Ty::Int { min: 1 }, Def::Int(10)),
    Key::new("topN", Ty::Int { min: 0 }, Def::Int(0)),
    Key::new("bottomN", Ty::Int { min: 0 }, Def::Int(0)),
    Key::new(
        "similarityCutoff",
        // GDS `NodeSimilarityBaseConfig.similarityCutoff`: [0, 1].
        UNIT,
        Def::Float(1.0e-42),
    ),
    Key::new("degreeCutoff", Ty::Int { min: 1 }, Def::Int(1)),
    Key::new(
        "upperDegreeCutoff",
        Ty::Int { min: 1 },
        Def::Int(2_147_483_647),
    ),
    Key::new(
        "similarityMetric",
        Ty::Choice(&["JACCARD", "OVERLAP", "COSINE"]),
        Def::Str("JACCARD"),
    ),
    Key::new("useComponents", Ty::Bool, Def::Bool(false)),
    Key::new("relationshipWeightProperty", Ty::Str, Def::Absent),
];

const FILTER_KEYS: [Key; 2] = [
    Key::new("sourceNodeFilter", Ty::NodeFilter, Def::Absent),
    Key::new("targetNodeFilter", Ty::NodeFilter, Def::Absent),
];

const NODE_SIMILARITY_WRITE: &[&str] = &[
    "preProcessingMillis",
    "computeMillis",
    "writeMillis",
    "postProcessingMillis",
    "nodesCompared",
    "relationshipsWritten",
    "similarityDistribution",
    "configuration",
];

/// ALG-105: `gds.nodeSimilarity.stream`, `.write`.
pub(crate) const NODE_SIMILARITY: Entry = Entry {
    algs: &[105],
    stream: "gds.nodeSimilarity.stream",
    write: Some("gds.nodeSimilarity.write"),
    keys: NODE_SIMILARITY_KEYS,
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    stream_columns: SIMILARITY_ROWS,
    write_columns: NODE_SIMILARITY_WRITE,
    run: run_node_similarity,
    write_keys: SIMILARITY_WRITE_KEYS,
    write_kind: WriteKind::RelsProp {
        src: 0,
        dst: 1,
        value: 2,
    },
    ..Entry::BASE
};

/// The keys of the filtered ALG-105.
const NODE_SIMILARITY_FILTERED_KEYS: &[Key] = &{
    let mut k = [FILTER_KEYS[0]; 12];
    let mut i = 0;
    while i < 10 {
        k[i] = NODE_SIMILARITY_KEYS[i];
        i += 1;
    }
    k[10] = FILTER_KEYS[0];
    k[11] = FILTER_KEYS[1];
    k
};

/// ALG-105: `gds.nodeSimilarity.filtered.stream`, `.write`.
pub(crate) const NODE_SIMILARITY_FILTERED: Entry = Entry {
    stream: "gds.nodeSimilarity.filtered.stream",
    write: Some("gds.nodeSimilarity.filtered.write"),
    keys: NODE_SIMILARITY_FILTERED_KEYS,
    node_labels: true,
    ..NODE_SIMILARITY
};

/// The keys of ALG-106.
const KNN_KEYS: &[Key] = &[
    Key::new("nodeProperties", Ty::Props, Def::Required),
    Key::new("topK", Ty::Int { min: 1 }, Def::Int(10)),
    Key::new(
        "sampleRate",
        Ty::Float {
            min: 0.0,
            max: 1.0,
            max_open: false,
        },
        Def::Float(0.5),
    ),
    Key::new("deltaThreshold", UNIT, Def::Float(0.001)),
    Key::new("maxIterations", Ty::Int { min: 1 }, Def::Int(100)),
    Key::new("randomJoins", Ty::Int { min: 0 }, Def::Int(10)),
    Key::new(
        "initialSampler",
        Ty::Choice(&["UNIFORM", "RANDOMWALK"]),
        Def::Str("UNIFORM"),
    ),
    Key::new("perturbationRate", UNIT, Def::Float(0.0)),
    Key::new("similarityCutoff", UNIT, Def::Float(0.0)),
];

const KNN_WRITE: &[&str] = &[
    "preProcessingMillis",
    "computeMillis",
    "writeMillis",
    "postProcessingMillis",
    "nodesCompared",
    "relationshipsWritten",
    "didConverge",
    "ranIterations",
    "nodePairsConsidered",
    "similarityDistribution",
    "configuration",
];

/// ALG-106: `gds.knn.stream`, `.write`.
pub(crate) const KNN: Entry = Entry {
    algs: &[106],
    stream: "gds.knn.stream",
    write: Some("gds.knn.write"),
    keys: KNN_KEYS,
    parallel: true,
    randomised: true,
    vector_props: &["nodeProperties"],
    stream_columns: SIMILARITY_ROWS,
    write_columns: KNN_WRITE,
    run: run_knn,
    write_keys: SIMILARITY_WRITE_KEYS,
    write_kind: WriteKind::RelsProp {
        src: 0,
        dst: 1,
        value: 2,
    },
    ..Entry::BASE
};

/// The keys of the filtered ALG-106.
const KNN_FILTERED_KEYS: &[Key] = &{
    let mut k = [FILTER_KEYS[0]; 12];
    let mut i = 0;
    while i < 9 {
        k[i] = KNN_KEYS[i];
        i += 1;
    }
    k[9] = FILTER_KEYS[0];
    k[10] = FILTER_KEYS[1];
    k[11] = Key::new("seedTargetNodes", Ty::Bool, Def::Bool(false));
    k
};

/// ALG-106: `gds.knn.filtered.stream`, `.write`.
pub(crate) const KNN_FILTERED: Entry = Entry {
    stream: "gds.knn.filtered.stream",
    write: Some("gds.knn.filtered.write"),
    keys: KNN_FILTERED_KEYS,
    node_labels: true,
    ..KNN
};

/// The nodes a filter key admits, by dense index; `None` for no filter.
///
/// # Errors
///
/// As [`super::mem::Mem::grow`].
fn filter<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    key: &str,
) -> Result<Option<Vec<bool>>, Error> {
    if !r.cfg.has(key) {
        return Ok(None);
    }
    let mut ok = r.mem.vec(p.node_count(), false)?;
    if let Value::List(l) = r.cfg.get(key) {
        // Their identifiers, a list that doubles as it grows, the old
        // buffer held during the move.
        r.mem.grow(l.len() * 3 * size_of::<u64>())?;
    }
    match r.cfg.get(key) {
        Value::String(label) => {
            let t = r.token(TokenKind::Label, label).ok_or_else(|| {
                invalid(&format!(
                    "{key} names a label that the database does not hold"
                ))
            })?;
            for (v, x) in ok.iter_mut().enumerate() {
                *x = p.labels_of(v).contains(&t);
            }
        }
        _ => {
            for id in r.cfg.nodes(key) {
                ok[node_index(p, &Value::Node(id), key)?] = true;
            }
        }
    }
    Ok(Some(ok))
}

/// The similarity distribution of a write mode's summary; the caller
/// reserves the second array of its sort, as long as `xs`.
///
/// # Errors
///
/// The status check's error.
fn distribution(xs: Vec<f64>, sched: &Sched) -> Result<Value, Error> {
    let record = super::distribution(xs, &mut Pace::new(sched));
    sched.status()?;
    Ok(record)
}

/// A similarity metric of ALG-105.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Metric {
    Jaccard,
    Overlap,
    Cosine,
}

/// The smaller of two numbers, NaN when one is NaN: a missing weight
/// leaves its pairs without a similarity, as in GDS, where `f64::min` would
/// skip it (rmp #483).
fn least(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

/// The similarity of two sorted vectors, with their weights when
/// weighted (module documentation).
fn similarity(m: Metric, a: &[usize], wa: &[f64], b: &[usize], wb: &[f64], weighted: bool) -> f64 {
    let (mut i, mut j) = (0, 0);
    if !weighted {
        let mut inter = 0usize;
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Equal => {
                    inter += 1;
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
            }
        }
        let inter = inter as f64;
        return match m {
            Metric::Jaccard => {
                let union = a.len() as f64 + b.len() as f64 - inter;
                if union == 0.0 { 0.0 } else { inter / union }
            }
            Metric::Overlap => inter / (a.len().min(b.len()) as f64),
            Metric::Cosine => inter / ((a.len() as f64).sqrt() * (b.len() as f64).sqrt()),
        };
    }
    // Weighted: (min, max) for Jaccard, (top, Σ a, Σ b) for overlap,
    // (dot, Σ a², Σ b²) for cosine.
    let (mut x, mut y, mut z) = (0.0, 0.0, 0.0);
    let add_a = |w: f64, y: &mut f64| *y += if m == Metric::Cosine { w * w } else { w };
    let add_b = |w: f64, y: &mut f64, z: &mut f64| match m {
        Metric::Jaccard => *y += w,
        Metric::Overlap => *z += w,
        Metric::Cosine => *z += w * w,
    };
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                let (w1, w2) = (wa[i], wb[j]);
                match m {
                    Metric::Jaccard => {
                        x += least(w1, w2);
                        y += -least(-w1, -w2);
                    }
                    Metric::Overlap => {
                        x += least(w1, w2);
                        y += w1;
                        z += w2;
                    }
                    Metric::Cosine => {
                        x += w1 * w2;
                        y += w1 * w1;
                        z += w2 * w2;
                    }
                }
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => {
                add_a(wa[i], &mut y);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                add_b(wb[j], &mut y, &mut z);
                j += 1;
            }
        }
    }
    for w in &wa[i..] {
        add_a(*w, &mut y);
    }
    for w in &wb[j..] {
        add_b(*w, &mut y, &mut z);
    }
    match m {
        Metric::Jaccard => x / y,
        Metric::Overlap => x / least(y, z),
        Metric::Cosine => x / (y * z).sqrt(),
    }
}

/// The components of the undirected projection (union-find), by node.
///
/// # Errors
///
/// As [`super::mem::Mem::grow`]; 25N14 once the statement is stopped.
fn components<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Vec<usize>, Error> {
    let n = p.node_count();
    let mut parent = r.mem.vec(n, 0usize)?;
    for (v, x) in parent.iter_mut().enumerate() {
        *x = v;
    }
    fn find(parent: &mut [usize], mut v: usize) -> usize {
        while parent[v] != v {
            parent[v] = parent[parent[v]];
            v = parent[v];
        }
        v
    }
    for v in 0..n {
        r.mem.st.tick()?;
        for (w, _) in p.out(v).chain(p.inc(v)) {
            let (a, b) = (find(&mut parent, v), find(&mut parent, w.index()));
            if a != b {
                parent[a.max(b)] = a.min(b);
            }
        }
    }
    // In place: a root stays its own parent.
    for v in 0..n {
        parent[v] = find(&mut parent, v);
    }
    Ok(parent)
}

/// A scored pair, ordered best first: by similarity (descending when
/// `top`), then by index.
fn better(top: bool, a: (f64, usize), b: (f64, usize)) -> bool {
    let c = if top {
        b.0.total_cmp(&a.0)
    } else {
        a.0.total_cmp(&b.0)
    };
    c.then(a.1.cmp(&b.1)) == std::cmp::Ordering::Less
}

/// Keeps the `k` best of `list` (module documentation), sorted best first.
fn keep_best(list: &mut Vec<(f64, usize)>, k: usize, top: bool) {
    // No two entries are equal, and the stable sort needs a buffer.
    list.sort_unstable_by(|a, b| {
        if better(top, *a, *b) {
            std::cmp::Ordering::Less
        } else if better(top, *b, *a) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    list.truncate(k);
}

fn run_node_similarity(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => node_similarity(p, r))
}

fn node_similarity<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let cfg = r.cfg;
    if cfg.given("topK") && cfg.given("bottomK") {
        return Err(invalid("topK and bottomK cannot be combined"));
    }
    if cfg.given("topN") && cfg.given("bottomN") && cfg.int("bottomN") != 0 && cfg.int("topN") != 0
    {
        return Err(invalid("topN and bottomN cannot be combined"));
    }
    if cfg.int("upperDegreeCutoff") < cfg.int("degreeCutoff") {
        return Err(invalid(
            "the value of upperDegreeCutoff cannot be smaller than degreeCutoff",
        ));
    }
    let n = p.node_count();
    let weighted = cfg.str("relationshipWeightProperty").is_some();
    let metric = match cfg.str("similarityMetric") {
        Some("OVERLAP") => Metric::Overlap,
        Some("COSINE") => Metric::Cosine,
        _ => Metric::Jaccard,
    };
    let top_k = !cfg.given("bottomK");
    let k = usize::try_from(cfg.int(if top_k { "topK" } else { "bottomK" })).unwrap_or(usize::MAX);
    let bottom_n = cfg.given("bottomN") && cfg.int("bottomN") != 0;
    let top_n = !bottom_n;
    let nn = usize::try_from(cfg.int(if bottom_n { "bottomN" } else { "topN" })).unwrap_or(0);
    let cutoff = cfg.float("similarityCutoff");
    let (lo, hi) = (cfg.int("degreeCutoff"), cfg.int("upperDegreeCutoff"));
    let has_filters = cfg.has("sourceNodeFilter") || cfg.has("targetNodeFilter");
    let sources_ok = if has_filters {
        filter(p, r, "sourceNodeFilter")?
    } else {
        None
    };
    let targets_ok = if has_filters {
        filter(p, r, "targetNodeFilter")?
    } else {
        None
    };
    // The vectors: sorted distinct targets and their weights, a derived CSR
    // on disk (design Q5 §5.4): one sort keyed `v ‖ w ‖ edge id`, the
    // first entry of each pair kept, so the first parallel edge is the one
    // of lowest element identifier, as GDS keeps the first in relationship
    // order (measured, rmp #65: cosine of zipf60 nodes 0 and 25); the
    // payload is the edge's weight.
    let mut vectors = RunCsr::new(r.mem, n, true, Equal::Dedupe);
    for v in 0..n {
        r.mem.st.tick()?;
        for (w, slot) in p.out(v) {
            let w = w.index();
            if w != v {
                let x = if weighted { p.edge_prop(0, slot) } else { 1.0 };
                vectors.push(r.mem, v, w, p.edge_id(slot), x.to_bits())?;
            }
        }
    }
    p.check()?;
    let vectors = Derived::new(vectors.finish(r.mem)?, p.sticky_arc());
    r.mem.grow(n * 2)?;
    let admitted: Vec<bool> = (0..n)
        .map(|v| {
            let degree = vectors.of(v).len() as i64;
            degree >= lo && degree <= hi
        })
        .collect();
    let comp = if cfg.bool("useComponents") {
        Some(components(p, r)?)
    } else {
        None
    };
    let is_source = |v: usize| admitted[v] && sources_ok.as_ref().is_none_or(|f| f[v]);
    let is_target = |v: usize| admitted[v] && targets_ok.as_ref().is_none_or(|f| f[v]);
    let count = (0..n).filter(|v| is_target(*v)).count();
    r.mem.grow(count * size_of::<usize>())?;
    let mut targets: Vec<usize> = Vec::with_capacity(count);
    targets.extend((0..n).filter(|v| is_target(*v)));
    // Kept until the merge: each source's best `k`, copied at their length,
    // and its entry in the block's output. Per worker: one source's
    // candidates and two vectors read from disk (each at most the largest
    // degree), all allocated at their bounds.
    let max_degree = (0..n).map(|v| vectors.of(v).len()).max().unwrap_or(0);
    r.sched.reduce_workers(
        r.mem,
        n * (k.min(targets.len()) * size_of::<(f64, usize)>() + 48),
        targets.len() * size_of::<(f64, usize)>() + max_degree * 32,
    )?;
    let (vectors, targets) = (&vectors, &targets);
    let read = |v: usize, col: &mut Vec<usize>, w: &mut Vec<f64>| {
        col.clear();
        w.clear();
        let mut it = vectors.of(v).with_payload();
        while let Some((c, x)) = it.next_pair() {
            col.push(c);
            w.push(f64::from_bits(x));
        }
    };
    let sched = r.sched;
    let per_block = sched.map(|_, range| {
        let mut out: Vec<(usize, Vec<(f64, usize)>)> = Vec::with_capacity(range.len());
        let mut pace = Pace::new(sched);
        let (mut a, mut b) = (
            Vec::with_capacity(max_degree),
            Vec::with_capacity(max_degree),
        );
        let (mut wa, mut wb) = (
            Vec::with_capacity(max_degree),
            Vec::with_capacity(max_degree),
        );
        let mut list = Vec::with_capacity(targets.len());
        for s in range.filter(|s| is_source(*s)) {
            read(s, &mut a, &mut wa);
            list.clear();
            for &t in targets {
                if t == s || comp.as_ref().is_some_and(|c| c[s] != c[t]) {
                    continue;
                }
                read(t, &mut b, &mut wb);
                // A source compares every target (rmp #417).
                if !pace.go(1 + a.len() + b.len()) {
                    return out;
                }
                let x = similarity(metric, &a, &wa, &b, &wb, weighted);
                if x >= cutoff {
                    list.push((x, t));
                }
            }
            keep_best(&mut list, k, top_k);
            trace!("source", "{s} {list:?}");
            out.push((s, list.as_slice().to_vec()));
        }
        out
    })?;
    vectors.check()?;
    let compared = per_block.iter().map(Vec::len).sum::<usize>();
    // Up to `topK` pairs per source, allocated at their number, reserved
    // first (rmp #416).
    let kept: usize = per_block.iter().flatten().map(|(_, l)| l.len()).sum();
    r.mem.grow(kept * size_of::<(f64, usize, usize)>())?;
    let mut pairs: Vec<(f64, usize, usize)> = Vec::with_capacity(kept);
    pairs.extend(
        per_block
            .into_iter()
            .flatten()
            .flat_map(|(s, list)| list.into_iter().map(move |(x, t)| (x, s, t))),
    );
    if nn > 0 {
        // No two pairs are equal, and the stable sort needs a buffer.
        pairs.sort_unstable_by(|a, b| {
            let c = if top_n {
                b.0.total_cmp(&a.0)
            } else {
                a.0.total_cmp(&b.0)
            };
            c.then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2))
        });
        pairs.truncate(nn);
    }
    let mut rows = OutRows::new();
    r.mem.grow(pairs.len() * size_of::<f64>())?;
    let xs: Vec<f64> = pairs.iter().map(|p| p.0).collect();
    for (x, s, t) in pairs {
        r.mem.st.tick()?;
        r.emit(
            &mut rows,
            vec![
                Value::Int(p.id(s).cast_signed()),
                Value::Int(p.id(t).cast_signed()),
                Value::Float(x),
            ],
        )?;
    }
    // The second array of its sort lies in the reservation of `pairs`, which
    // are gone.
    let dist = distribution(xs, r.sched)?;
    Ok(Output::Rows {
        rows,
        extra: vec![
            (
                "nodesCompared",
                Value::Int(i64::try_from(compared).unwrap_or(i64::MAX)),
            ),
            ("similarityDistribution", dist),
        ],
    })
}

/// A KNN similarity of one property (module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnnMetric {
    Scalar,
    Cosine,
    Euclidean,
    Pearson,
    Jaccard,
    Overlap,
}

/// The similarity of two values of one property.
fn knn_similarity(m: KnnMetric, a: &[f64], b: &[f64]) -> f64 {
    use super::functions::{cosine, euclidean_distance};
    match m {
        KnnMetric::Scalar => 1.0 / (1.0 + (a[0] - b[0]).abs()),
        KnnMetric::Cosine => f64::midpoint(cosine(a, b), 1.0),
        KnnMetric::Euclidean => 1.0 / (1.0 + euclidean_distance(a, b)),
        KnnMetric::Pearson => f64::midpoint(pearson_raw(a, b), 1.0),
        KnnMetric::Jaccard | KnnMetric::Overlap => {
            let mut sa: Vec<u64> = a.iter().map(|x| x.to_bits()).collect();
            let mut sb: Vec<u64> = b.iter().map(|x| x.to_bits()).collect();
            sa.sort_unstable();
            sa.dedup();
            sb.sort_unstable();
            sb.dedup();
            let inter = sa.iter().filter(|x| sb.binary_search(x).is_ok()).count() as f64;
            if m == KnnMetric::Jaccard {
                let union = sa.len() as f64 + sb.len() as f64 - inter;
                if union == 0.0 { 0.0 } else { inter / union }
            } else {
                let den = sa.len().min(sb.len()) as f64;
                if den == 0.0 { 0.0 } else { inter / den }
            }
        }
    }
}

/// Pearson's r without GDS's 0 for undefined (KNN keeps NaN, GDS
/// `Pearson.doubleMetric`).
fn pearson_raw(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len() as f64;
    let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
    let (mut dot, mut xx, mut yy) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (dx, dy) = (x - ma, y - mb);
        dot += dx * dy;
        xx += dx * dx;
        yy += dy * dy;
    }
    dot / (xx * yy).sqrt()
}

/// The properties and metrics of a KNN run.
struct Props {
    vectors: Vec<(super::projection::Vectors, KnnMetric)>,
}

impl Props {
    fn similarity(&self, u: usize, v: usize) -> f64 {
        let mut sum = 0.0;
        for (vs, m) in &self.vectors {
            sum += knn_similarity(*m, vs.of(u), vs.of(v));
        }
        sum / self.vectors.len() as f64
    }
}

/// One neighbour of a KNN list.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Nb {
    id: usize,
    sim: f64,
    new: bool,
}

/// The split of a node's list for a round: its old and its sampled new
/// neighbours, and the list itself.
type Split = (Vec<usize>, Vec<usize>, Vec<Nb>);

/// Inserts `(id, sim)` into the sorted list `l` of at most `k` entries
/// (best first, ties to the lower index) unless `id` is in it or it is
/// no better than the worst of a full list; `force` replaces the worst
/// with a candidate of equal similarity (GDS `NeighborList.add`:107-115,
/// `perturbationRate`); returns whether the list changed.
fn update(l: &mut Vec<Nb>, k: usize, id: usize, sim: f64, force: bool) -> bool {
    if l.iter().any(|x| x.id == id) {
        return false;
    }
    let pos = l
        .iter()
        .position(|x| sim > x.sim || (sim == x.sim && id < x.id))
        .unwrap_or(l.len());
    if pos >= k {
        if !force || l.last().is_none_or(|w| w.sim != sim) {
            return false;
        }
        l.pop();
        l.push(Nb { id, sim, new: true });
        return true;
    }
    l.insert(pos, Nb { id, sim, new: true });
    l.truncate(k);
    true
}

/// `count` distinct members of `from` drawn uniformly (a partial
/// Fisher-Yates shuffle), in drawing order.
fn sample(g: &mut rand::rngs::ChaCha8Rng, from: &[usize], count: usize) -> Vec<usize> {
    let mut pool = from.to_vec();
    let count = count.min(pool.len());
    for i in 0..count {
        let j = g.random_range(i..pool.len());
        pool.swap(i, j);
    }
    pool.truncate(count);
    pool
}

/// The pairs a segment of the kNN join compares: at least
/// [`SEGMENT_MIN`], so that a segment costs more than starting its worker,
/// and at most about [`SEGMENT_MAX`], which bounds the memory of its
/// similarities.
const SEGMENT_MIN: usize = 1 << 10;
const SEGMENT_MAX: usize = 1 << 16;

/// What one node joins in a kNN round: its old and its new neighbours, each
/// with a sample of the nodes that hold it so, and its random candidates.
/// Its pairs form rows: one per new neighbour, then one for the node itself.
struct Join {
    node: usize,
    old: Vec<usize>,
    new: Vec<usize>,
    random: Vec<usize>,
}

impl Join {
    fn rows(&self) -> usize {
        self.new.len() + 1
    }

    /// The first element of the pairs of row `row`, and the lists of the
    /// second: the later new and all the old neighbours of a new one, or the
    /// random candidates of the node (`all` in their place, if given).
    fn row<'a>(&'a self, row: usize, all: Option<&'a [usize]>) -> (usize, [&'a [usize]; 2]) {
        match self.new.get(row) {
            Some(a) => (*a, [&self.new[row + 1..], &self.old]),
            None => (self.node, [all.unwrap_or(&self.random), &[]]),
        }
    }

    /// The pairs of row `row` in generation order; a node is not its own
    /// neighbour.
    fn pairs<'a>(
        &'a self,
        row: usize,
        all: Option<&'a [usize]>,
    ) -> impl Iterator<Item = (usize, usize)> + 'a {
        let (a, [x, y]) = self.row(row, all);
        x.iter()
            .chain(y)
            .filter(move |b| **b != a)
            .map(move |b| (a, *b))
    }

    /// At least the number of pairs of row `row`.
    fn row_len(&self, row: usize, all: Option<&[usize]>) -> usize {
        let (_, [x, y]) = self.row(row, all);
        x.len() + y.len()
    }
}

/// Consecutive rows of a list of [`Join`]s, from one (join, row) up to
/// another, and at least the number of their pairs.
struct Segment {
    from: (usize, usize),
    to: (usize, usize),
    pairs: usize,
}

impl Segment {
    /// The segment that starts at `from` and ends with the row that brings
    /// it to `size` pairs, or with the last row.
    fn cut(joins: &[Join], from: (usize, usize), size: usize, all: Option<&[usize]>) -> Segment {
        let (mut to, mut pairs) = (from, 0);
        while pairs < size && to.0 < joins.len() {
            let join = &joins[to.0];
            pairs += join.row_len(to.1, all);
            to.1 += 1;
            if to.1 == join.rows() {
                to = (to.0 + 1, 0);
            }
        }
        Segment { from, to, pairs }
    }

    fn rows<'a>(&self, joins: &'a [Join]) -> impl Iterator<Item = (&'a Join, usize)> + 'a {
        let (from, to) = (self.from, self.to);
        joins[from.0..]
            .iter()
            .zip(from.0..=to.0)
            .flat_map(move |(join, i)| {
                let first = if i == from.0 { from.1 } else { 0 };
                let last = if i == to.0 { to.1 } else { join.rows() };
                (first..last).map(move |row| (join, row))
            })
    }
}

/// The most random candidates a node of a kNN run over `n` nodes draws per
/// round; a node asked for more proposes each of the `targets` once.
///
/// Draws are with replacement, so `d` of them miss a given target with
/// probability `(1 − 1/t)^d ≤ e^(−d/t)`, and any target of any node with at
/// most `n · t · e^(−d/t)`. Past `d = t (ln(n t) + 40)` that is below
/// `e^-40`, about 4e-18: the draws would reach every target too. A round in
/// which every node proposes every target leaves the exact neighbours, which
/// later rounds cannot change. So `randomJoins` up to this number gives the
/// lists its draws always gave, and a larger one those same exact lists,
/// without the memory and the time of the draws (rmp #418). Only
/// `perturbationRate`, which draws once per proposal, may then choose other
/// neighbours of equal similarity.
fn most_draws(n: usize, targets: usize) -> usize {
    let t = targets as f64;
    // The cast saturates; without targets there is nothing to draw.
    (t * ((n as f64 * t).max(1.0).ln() + 40.0)).ceil() as usize
}

fn run_knn(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => knn(p, r))
}

fn knn<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let cfg = r.cfg;
    let n = p.node_count();
    let names = cfg.props("nodeProperties");
    let mut vectors = Vec::new();
    for (i, (_, metric)) in names.iter().enumerate() {
        let vs = p.vectors(i, r.mem)?;
        let m = match metric.as_deref() {
            None if vs.scalar => KnnMetric::Scalar,
            None | Some("COSINE") => KnnMetric::Cosine,
            Some("EUCLIDEAN") => KnnMetric::Euclidean,
            Some("PEARSON") => KnnMetric::Pearson,
            Some("JACCARD") => KnnMetric::Jaccard,
            Some("OVERLAP") => KnnMetric::Overlap,
            Some(_) => {
                return Err(invalid(
                    "the configuration key nodeProperties must name a similarity metric: \
                     COSINE, EUCLIDEAN, PEARSON, JACCARD, OVERLAP",
                ));
            }
        };
        let len = (0..n).map(|v| vs.of(v).len()).max().unwrap_or(0);
        if (0..n).any(|v| vs.of(v).is_empty() || vs.of(v).len() != len) {
            return Err(invalid(
                "every node needs each property that nodeProperties names, with values of one \
                 length",
            ));
        }
        vectors.push((vs, m));
    }
    let props = Props { vectors };
    // A list holds at most the other nodes, so a larger `topK` finds nothing
    // more; the default stays as it is on graphs smaller than it.
    let k = usize::try_from(cfg.int("topK"))
        .unwrap_or(usize::MAX)
        .min(n.max(10));
    let sources_ok = filter(p, r, "sourceNodeFilter")?;
    let targets_ok = filter(p, r, "targetNodeFilter")?;
    let is_target = |v: usize| targets_ok.as_ref().is_none_or(|f| f[v]);
    let mut targets: Vec<usize> = Vec::with_capacity(n);
    targets.extend((0..n).filter(|v| is_target(*v)));
    let seed = cfg.seed();
    let rate = cfg.float("sampleRate");
    if rate <= 0.0 {
        // GDS `KnnBaseConfig.sampleRate`: (0, 1].
        return Err(invalid("sampleRate must be above 0"));
    }
    let rho = ((rate * k as f64) as usize).max(1);
    let draws = usize::try_from(cfg.int("randomJoins")).unwrap_or(usize::MAX);
    let (draws, all) = if draws > most_draws(n, targets.len()) {
        (0, Some(targets.as_slice()))
    } else {
        (draws, None)
    };
    let walk = cfg.str("initialSampler") == Some("RANDOMWALK");
    let perturbation = cfg.float("perturbationRate");
    let max_iterations = cfg.int("maxIterations").cast_unsigned();
    let delta = cfg.float("deltaThreshold");
    let sched = r.sched;
    // The most neighbours of a node, and the most sampled from a reverse
    // list.
    let kept = k.min(targets.len());
    let sampled = rho.min(n);
    // The numbers one comparison reads.
    let width: usize = match n {
        0 => 0,
        _ => props.vectors.iter().map(|(vs, _)| vs.of(0).len()).sum(),
    };
    let block = super::sched::block_size(n);
    let id = size_of::<usize>();
    // The longest lists of a join, and its longest row.
    let joined = kept + 2 * sampled;
    let row = joined.max(all.map_or(draws, <[usize]>::len));
    sched.reduce_workers(
        r.mem,
        // Per node: its index among the targets; its list, with room for one
        // more while a neighbour is inserted; its split; its two reverse
        // lists and their lengths. The old and the new neighbours of all
        // nodes, and so their reverse lists, hold at most `kept` indexes per
        // node.
        n.saturating_mul(
            id + size_of::<Vec<Nb>>()
                + size_of::<Split>()
                + 2 * size_of::<Vec<usize>>()
                + size_of::<(usize, usize)>()
                + size_of::<Nb>()
                + kept.saturating_mul(size_of::<Nb>() + 2 * id),
        ),
        // Per worker: the joins of a block, listed twice while the blocks of
        // a wave are put together; the similarities of a segment; the pools
        // of the samples; the sorted values of one comparison.
        block
            .saturating_mul(
                (2 * size_of::<Join>())
                    .saturating_add(joined.saturating_add(draws).saturating_mul(id)),
            )
            .saturating_add((SEGMENT_MAX + row).saturating_mul(size_of::<f64>()))
            .saturating_add((2 * n + 4 * kept + 2 * width).saturating_mul(id)),
    )?;
    // Initial samples.
    let targets_ref = &targets;
    // One generator per block, kept across the rounds (TS-25 Randomness).
    let blocks = n.div_ceil(super::sched::block_size(n));
    let gens: Vec<Mutex<rand::rngs::ChaCha8Rng>> =
        (0..blocks).map(|b| Mutex::new(rng(seed, b))).collect();
    let gen_of = |b: usize| gens[b].lock().unwrap_or_else(PoisonError::into_inner);
    let mut lists: Vec<Vec<Nb>> = vec![Vec::new(); n];
    sched.fill(&mut lists, |b, range, out| {
        let mut g = gen_of(b);
        let mut pace = Pace::new(sched);
        for (l, v) in out.iter_mut().zip(range) {
            if !sched.go_on() {
                return;
            }
            *l = Vec::with_capacity(kept + 1);
            let mut picked: Vec<usize> = Vec::with_capacity(kept);
            if walk {
                let mut at = v;
                for _ in 0..(4 * k) {
                    // The edges of a node are not bounded by `n`: counted,
                    // not listed.
                    let mut next = p.out(at).chain(p.inc(at));
                    let degree = next.clone().count();
                    if degree == 0 || picked.len() >= k {
                        break;
                    }
                    if !pace.go(2 * degree + picked.len()) {
                        return;
                    }
                    let Some((w, _)) = next.nth(g.random_range(0..degree)) else {
                        break;
                    };
                    at = w.index();
                    if at != v && is_target(at) && !picked.contains(&at) {
                        picked.push(at);
                    }
                }
            }
            let mut rest: Vec<usize> = Vec::with_capacity(targets_ref.len());
            for t in targets_ref {
                if !pace.go(1 + picked.len()) {
                    return;
                }
                if *t != v && !picked.contains(t) {
                    rest.push(*t);
                }
            }
            let more = sample(&mut g, &rest, k.saturating_sub(picked.len()));
            picked.extend(more);
            trace!("init", "{v} {picked:?}");
            for t in picked {
                if !pace.go(width + 2 * l.len()) {
                    return;
                }
                update(l, k, t, props.similarity(v, t), false);
            }
        }
    })?;
    let mut ran = 0u64;
    let mut converged = false;
    let mut considered = 0u64;
    let mut perturb = rng(seed, blocks);
    while ran < max_iterations {
        r.mem.check_now()?;
        ran += 1;
        // Old and sampled new neighbours, by blocks.
        let mut split: Vec<Split> = lists
            .iter_mut()
            .map(|l| (Vec::new(), Vec::new(), std::mem::take(l)))
            .collect();
        sched.fill(&mut split, |b, range, out| {
            let mut g = gen_of(b);
            for (slot, _v) in out.iter_mut().zip(range) {
                if !sched.go_on() {
                    return;
                }
                let (old, new, l) = slot;
                let fresh: Vec<usize> = (0..l.len()).filter(|i| l[*i].new).collect();
                old.reserve_exact(l.len() - fresh.len());
                old.extend(l.iter().filter(|x| !x.new).map(|x| x.id));
                let taken = sample(&mut g, &fresh, rho);
                new.reserve_exact(taken.len());
                for i in taken {
                    new.push(l[i].id);
                    l[i].new = false;
                }
                trace!("split", "{_v} old={old:?} new={new:?}");
            }
        })?;
        let mut lengths = vec![(0usize, 0usize); n];
        for (l, (old, new, kept)) in lists.iter_mut().zip(&mut split) {
            r.mem.st.tick()?;
            *l = std::mem::take(kept);
            for u in old {
                lengths[*u].0 += 1;
            }
            for u in new {
                lengths[*u].1 += 1;
            }
        }
        let mut old_rev: Vec<Vec<usize>> =
            lengths.iter().map(|x| Vec::with_capacity(x.0)).collect();
        let mut new_rev: Vec<Vec<usize>> =
            lengths.iter().map(|x| Vec::with_capacity(x.1)).collect();
        for (v, (old, new, _)) in split.iter().enumerate() {
            r.mem.st.tick()?;
            for u in old {
                old_rev[*u].push(v);
            }
            for u in new {
                new_rev[*u].push(v);
            }
        }
        let (split, old_rev, new_rev) = (&split, &old_rev, &new_rev);
        // The neighbours `from` and a sample of `reverse`, each once.
        let with_sample = |g: &mut rand::rngs::ChaCha8Rng, from: &[usize], reverse: &[usize]| {
            let mut out = Vec::with_capacity(from.len() + rho.min(reverse.len()));
            out.extend_from_slice(from);
            for u in sample(g, reverse, rho) {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
            out
        };
        let draw_block = |b: usize, range: std::ops::Range<usize>| {
            let mut g = gen_of(b);
            let mut out: Vec<Join> = Vec::with_capacity(range.len());
            for v in range {
                if !sched.go_on() {
                    break;
                }
                let old = with_sample(&mut g, &split[v].0, &old_rev[v]);
                let new = with_sample(&mut g, &split[v].1, &new_rev[v]);
                trace!("join", "{v} old={old:?} new={new:?}");
                let mut random = Vec::with_capacity(draws);
                for _ in 0..draws {
                    let u = targets_ref[g.random_range(0..targets_ref.len())];
                    trace!("random", "{v} {u}");
                    random.push(u);
                }
                out.push(Join {
                    node: v,
                    old,
                    new,
                    random,
                });
            }
            out
        };
        let workers = sched.worker_count();
        let mut updates = 0u64;
        // Compares the pairs of `joins` and applies their proposals, then
        // empties it. The pairs do not depend on the lists, so applying some
        // before the others are compared changes no result.
        let mut pace = Pace::new(sched);
        // The trace of the updates: emitted after the joins of the round, as
        // the waves depend on the number of workers and a trace does not
        // (`super::trace`).
        #[cfg(test)]
        let mut traced: Vec<String> = Vec::new();
        let mut apply = |joins: &mut Vec<Join>| -> Result<(), Error> {
            let pairs: usize = joins
                .iter()
                .flat_map(|j| (0..j.rows()).map(|row| j.row_len(row, all)))
                .sum();
            let size = pairs.div_ceil(workers).clamp(SEGMENT_MIN, SEGMENT_MAX);
            let mut at = (0, 0);
            while at.0 < joins.len() {
                let mut segments: Vec<Segment> = Vec::with_capacity(workers);
                while segments.len() < workers && at.0 < joins.len() {
                    let segment = Segment::cut(joins, at, size, all);
                    at = segment.to;
                    segments.push(segment);
                }
                let wave = sched.resized(segments.len());
                let compare = |segment: &Segment| {
                    let mut pace = Pace::new(&wave);
                    let mut out: Vec<f64> = Vec::with_capacity(segment.pairs);
                    for (join, row) in segment.rows(joins) {
                        for (a, b) in join.pairs(row, all) {
                            if !pace.go(1 + width) {
                                return out;
                            }
                            out.push(props.similarity(a, b));
                        }
                    }
                    out
                };
                let compared: Vec<Vec<Vec<f64>>> =
                    wave.map(|_, range| segments[range].iter().map(compare).collect())?;
                for (segment, sims) in segments.iter().zip(compared.iter().flatten()) {
                    considered += sims.len() as u64;
                    let mut sims = sims.iter().copied();
                    for (join, row) in segment.rows(joins) {
                        // A random candidate is proposed to the node only.
                        let both = row < join.new.len();
                        for ((a, b), s) in join.pairs(row, all).zip(&mut sims) {
                            for (to, of, ok) in [(a, b, is_target(b)), (b, a, both && is_target(a))]
                            {
                                if !ok {
                                    continue;
                                }
                                if !pace.go(1 + 2 * lists[to].len()) {
                                    return sched.status();
                                }
                                let force =
                                    perturbation > 0.0 && perturb.random::<f64>() < perturbation;
                                if update(&mut lists[to], k, of, s, force) {
                                    #[cfg(test)]
                                    if super::trace::on() {
                                        traced.push(format!("{to} {of} {s:?}"));
                                    }
                                    updates += 1;
                                }
                            }
                        }
                    }
                }
            }
            joins.clear();
            Ok(())
        };
        // By waves of as many blocks as workers, in block order, so that the
        // joins of one wave are held at once.
        let mut joins: Vec<Join> = Vec::with_capacity(workers * block);
        let mut drawn = 0;
        let mut applied = Ok(());
        sched.fold(&mut joins, draw_block, |joins, block| {
            joins.extend(block);
            drawn += 1;
            if drawn % workers == 0 && applied.is_ok() {
                applied = apply(joins);
            }
        })?;
        applied?;
        apply(&mut joins)?;
        #[cfg(test)]
        for update in traced {
            trace!("update", "{update}");
        }
        trace!(
            "round",
            "{ran} {updates} {:?}",
            lists
                .iter()
                .map(|l| l.iter().map(|x| x.id).collect::<Vec<usize>>())
                .collect::<Vec<_>>()
        );
        if (updates as f64) < delta * k as f64 * n as f64 {
            converged = true;
            break;
        }
    }
    let cutoff = cfg.float("similarityCutoff");
    let mut rows = OutRows::new();
    let mut xs: Vec<f64> = Vec::new();
    let mut compared = 0u64;
    for v in 0..n {
        if sources_ok.as_ref().is_some_and(|f| !f[v]) {
            continue;
        }
        compared += 1;
        for nb in &lists[v] {
            r.mem.st.tick()?;
            if nb.sim >= cutoff {
                r.mem.push(&mut xs, nb.sim)?;
                r.emit(
                    &mut rows,
                    vec![
                        Value::Int(p.id(v).cast_signed()),
                        Value::Int(p.id(nb.id).cast_signed()),
                        Value::Float(nb.sim),
                    ],
                )?;
            }
        }
    }
    // The second array of its sort.
    r.mem.grow(xs.len() * size_of::<f64>())?;
    let dist = distribution(xs, r.sched)?;
    let int = |x: u64| Value::Int(i64::try_from(x).unwrap_or(i64::MAX));
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("nodesCompared", int(compared)),
            ("didConverge", Value::Bool(converged)),
            ("ranIterations", int(ran)),
            ("nodePairsConsidered", int(considered)),
            ("similarityDistribution", dist),
        ],
    })
}

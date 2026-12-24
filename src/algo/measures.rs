//! The structural measures family (rmp #67): ALG-120 triangle count and
//! listing, ALG-121 local clustering coefficient, ALG-123 eccentricity,
//! ALG-128 girth, ALG-143 Laplacian matrix. 120 and 121 are parallel;
//! the others run on one worker.
//!
//! * **120, 121** (parallel) count over the simple undirected graph
//!   ([`super::kernels::simple`]): node `v`'s triangles are the edges
//!   among its neighbours, each triangle counted once over the
//!   degree-ordered orientation (below; rmp #167, #176);
//!   `gds.triangles` lists each triangle `(a, b, c)`, `a < b < c`, from
//!   its smallest node, by intersecting sorted rows, blocks concatenated
//!   in order. graphina @ `212717ec4749` `parallel/triangles.rs` (rayon)
//!   and LAGraph `LAGr_TriangleCount.c` count by row intersections (MIT
//!   and BSD methods, written here); GDS's `triangle/IntersectingTriangleCount
//!   .java` (studied) intersects sorted adjacency lists too. GDS's rules,
//!   measured on GDS 2026.09.0 (rmp #67): counts equal the simple graph's
//!   (parallel edges once, self-loops never); a node whose projected
//!   degree (parallel edges counted, a self-loop twice) exceeds
//!   `maxDegree` gets −1 and is in no triangle; the clustering
//!   coefficient is `2t / (d (d − 1))` with `d` the number of distinct
//!   neighbours, the node itself included when it has a self-loop
//!   (`LocalClusteringCoefficient.java`
//!   `degreeWithoutParallelRelationships`), 0 without triangles, NaN for
//!   an excluded node or a NaN `triangleCountProperty`. The average is
//!   the mean over every node, added in node order.
//! * **121 with `semantics: 'GRAPHALYTICS'`** (rmp #147 DECISION 1298):
//!   LDBC Graphalytics' coefficient (ldbc_graphalytics_docs @ `c0f8927`,
//!   `tex/definition.tex:296-321`), ported from the reference platform's
//!   `LocalClusteringCoefficientJob.java:43-69`
//!   (graphalytics-platforms-reference @ `deebd3a`, "Copyright 2015 Delft
//!   University of Technology", Apache-2.0). The orientation is not
//!   forced to `UNDIRECTED`. `N(v)` is the set of `v`'s in- and
//!   out-neighbours other than `v` ([`kernels::simple_undirected`]); `t`
//!   counts the ordered pairs `(u, w)` of `N(v)` joined by an edge `u →
//!   w` in the run's orientation, `Σ_{u ∈ N(v)} |N(v) ∩ N_out(u)|` over
//!   the sorted rows of [`kernels::simple`]; the coefficient is `t / (d (d
//!   − 1))`, `d = |N(v)|`, and 0 when `d < 2`. Parallel edges count once
//!   and self-loops never, as the set-based definition on Graphalytics'
//!   graphs, which have neither (`definition.tex:28`). Under `UNDIRECTED`
//!   it equals the coefficient above on a graph without self-loops.
//!   `triangleCountProperty` fails with 22N11.
//! * **120's counts and 121's triangles** (both semantics of 121; rmp
//!   #167, #176) are counted once each, not once per neighbour pair: the
//!   simple graph is oriented from lower to higher rank, a node's rank
//!   ordering it by degree, then by index, into a derived graph on disk
//!   whose rows hold the higher ranks ascending; each triangle `a < b < c`
//!   is found from `a` by merging `a`'s row past `b` with `b`'s row, and
//!   adds to each of its three nodes (GAP benchmark suite @ `941462c`
//!   `src/tc.cc:52-73, 96-97`, `OrderedCount` after `RelabelByDegree`,
//!   BSD-3-Clause; NetworKit @ `a5da93d` `TriangleEdgeScore.cpp:23-26`
//!   orients edges by degree with the index as the tie-break, MIT; methods
//!   written here). Blocks of ranks run in parallel and add to per-node
//!   atomic counters, so the counts are exact at any `concurrency`. The
//!   work is bounded by the sum, over the oriented edges, of the two rows'
//!   lengths, instead of the sum of the squared degrees. Each edge's
//!   payload holds its directions in the run's orientation, so a triangle
//!   adds, under Graphalytics' semantics, the number of edges joining the
//!   node's two partners. A node that `maxDegree` excludes (120) is left
//!   out of the orientation.
//! * **123** copies graphalgs @ `1f8a412ef4af` `src/metrics.rs`
//!   (`eccentricity`, `diameter`, `radius`, `weighted_eccentricity`; MIT,
//!   "Copyright (c) 2021 PrototypeRailGun", licence text in
//!   [`super::paths`]): a breadth-first search per node, or petgraph's
//!   `bellman_ford` (0.8.3 `src/algo/bellman_ford.rs`; MIT, licence text
//!   in [`super::projection`]; copied without the predecessors, with the
//!   status check inside, rmp #417) with `relationshipWeightProperty`; the
//!   eccentricity is
//!   the largest distance, infinite when a node is unreachable; the
//!   diameter the largest and the radius the smallest eccentricity.
//!   Modified: `f64` instead of `f32`; a negative cycle fails with 22N11.
//! * **128**: graphalgs's `girth` (`metrics.rs:534`) is not copied: its
//!   directed form is a depth-first search that misses shorter cycles,
//!   and its undirected form does not mark the start node. lpg runs
//!   NetworkX's method (`cycles.py` `girth`): a breadth-first search from
//!   every node; on the undirected projection each edge between two nodes
//!   that are not tree parent and child closes a cycle of at most
//!   `depth(u) + depth(v) + 1` edges, and the smallest over all starts is
//!   the girth. Parallel edges count once, as in NetworkX's simple graphs
//!   and graphalgs's undirected form; a self-loop is a cycle of one edge.
//!   On a directed projection the cycles are directed: from each start
//!   `s`, an edge `u → s` closes one of `depth(u) + 1` edges.
//! * **143** copies graphalgs `src/spec/laplacian.rs` (`laplacian_matrix`,
//!   nalgebra `DMatrix`): each edge `u → v`, `u ≠ v`, adds its weight (1
//!   without `relationshipWeightProperty`) to `L[u][u]` and subtracts it
//!   from `L[u][v]`. Modified: the projection lists an undirected edge
//!   from both ends, so the directed branch builds the symmetric matrix;
//!   the matrix's `n²` floats are reserved first, so a projection whose
//!   matrix exceeds the memory cap fails with 51N72 or 51N73.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use nalgebra::DMatrix;

use super::config::{Def, Key, SEMANTICS, Ty};
use super::derived::Derived;
use super::kernels::{self, Simple, id_value};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, Orientation, RunCsr, with_projection};
use super::sched::{Gate, Pace, Sched};
use super::structure::sort_paced;
use super::traversal::list_row_bytes;
use super::{Entry, OutRows, Output, Run};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::array::Equal;
use crate::types::Value;

const WEIGHT: Key = Key::new("relationshipWeightProperty", Ty::Str, Def::Absent);

const TRIANGLE_KEYS: &[Key] = &[
    Key::new("maxDegree", Ty::Int { min: 0 }, Def::Int(i64::MAX)),
    Key::new("labelFilter", Ty::Names, Def::EmptyList),
];

/// ALG-120: `gds.triangleCount.stream`, `.write`.
pub(crate) const TRIANGLE_COUNT: Entry = Entry {
    algs: &[120],
    stream: "gds.triangleCount.stream",
    write: Some("gds.triangleCount.write"),
    keys: TRIANGLE_KEYS,
    parallel: true,
    undirected: true,
    stream_columns: &["nodeId", "triangleCount"],
    write_columns: &[
        "globalTriangleCount",
        "nodeCount",
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "configuration",
        "postProcessingMillis",
    ],
    run: run_triangle_count,
    ..Entry::BASE
};

/// ALG-120: `gds.triangles` (stream only).
pub(crate) const TRIANGLES: Entry = Entry {
    algs: &[120],
    stream: "gds.triangles",
    keys: TRIANGLE_KEYS,
    parallel: true,
    undirected: true,
    stream_columns: &["nodeA", "nodeB", "nodeC"],
    run: run_triangles,
    ..Entry::BASE
};

/// ALG-121: `gds.localClusteringCoefficient.stream`, `.write`.
pub(crate) const LOCAL_CLUSTERING: Entry = Entry {
    algs: &[121],
    stream: "gds.localClusteringCoefficient.stream",
    write: Some("gds.localClusteringCoefficient.write"),
    keys: &[
        Key::new("triangleCountProperty", Ty::Str, Def::Absent),
        Key::new("forceSeedOptimization", Ty::Bool, Def::Bool(false)),
        SEMANTICS,
    ],
    parallel: true,
    undirected: true,
    node_props: &["triangleCountProperty"],
    stream_columns: &["nodeId", "localClusteringCoefficient"],
    write_columns: &[
        "averageClusteringCoefficient",
        "nodeCount",
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "configuration",
        "postProcessingMillis",
    ],
    run: run_local_clustering,
    ..Entry::BASE
};

/// ALG-123: `gds.eccentricity.stream`, `.write`.
pub(crate) const ECCENTRICITY: Entry = Entry {
    algs: &[123],
    stream: "gds.eccentricity.stream",
    write: Some("gds.eccentricity.write"),
    keys: &[WEIGHT],
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &["nodeId", "eccentricity"],
    write_columns: &[
        "nodePropertiesWritten",
        "diameter",
        "radius",
        "configuration",
    ],
    run: run_eccentricity,
    ..Entry::BASE
};

/// ALG-128: `gds.girth.stream`.
pub(crate) const GIRTH: Entry = Entry {
    algs: &[128],
    stream: "gds.girth.stream",
    stream_columns: &["girth"],
    run: run_girth,
    ..Entry::BASE
};

/// ALG-143: `gds.laplacianMatrix.stream`.
pub(crate) const LAPLACIAN: Entry = Entry {
    algs: &[143],
    stream: "gds.laplacianMatrix.stream",
    keys: &[WEIGHT],
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &["nodeId", "values"],
    run: run_laplacian,
    ..Entry::BASE
};

/// The nodes whose projected degree exceeds `maxDegree`, and fails on a
/// `labelFilter` (not supported: its GDS semantics are unverified).
fn excluded<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Vec<bool>, Error> {
    if !r.cfg.names("labelFilter").is_empty() {
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: labelFilter is not supported",
        ));
    }
    let max = usize::try_from(r.cfg.int("maxDegree")).unwrap_or(usize::MAX);
    let mut ex = r.mem.vec(p.node_count(), false)?;
    for (v, x) in ex.iter_mut().enumerate() {
        *x = p.out_degree(v) > max;
    }
    Ok(ex)
}

/// The triangles of each node over `s`, without the excluded nodes; −1
/// for an excluded node (module documentation), counted once each over the
/// degree-ordered orientation ([`Oriented`], rmp #176).
fn triangle_counts(s: &Simple, ex: &[bool], r: &mut Run<'_, '_>) -> Result<Vec<i64>, Error> {
    let up = Oriented::of(s, None, Some(ex), r.mem, r.sched)?;
    let t = up.triangles(r, false)?;
    drop(up);
    r.mem.grow(s.len() * size_of::<i64>())?;
    Ok(t.into_iter()
        .zip(ex)
        .map(|(c, x)| if *x { -1 } else { c as i64 })
        .collect())
}

/// The degree-ordered orientation of a simple undirected graph, for the
/// triangles of ALG-121 (rmp #167; module documentation): row `i` holds
/// the ranks above `i` adjacent to the node of rank `i`, ascending, each
/// with the directions of its edge as payload ([`UP`], [`DOWN`]); a node's
/// rank orders it by degree, then by index.
struct Oriented {
    up: Derived,
    /// The node of each rank.
    node: Vec<usize>,
}

/// Payload bit of an edge from the lower rank to the higher.
const UP: u64 = 1;
/// Payload bit of an edge from the higher rank to the lower.
const DOWN: u64 = 2;

impl Oriented {
    /// The orientation of `sym` (sorted rows, symmetric, without
    /// self-loops), whose edges and their directions are those of `dir`:
    /// every edge `v → u` of `dir` adds its direction to the pair `{v, u}`,
    /// and every pair of `sym` is an edge of `dir` one way or both. Without
    /// `dir`, every pair of `sym` is an edge both ways, pushed once. An edge
    /// with an end that `ex` marks is left out.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`] and [`RunCsr`]; the graphs' read errors; the
    /// status check's error.
    fn of(
        sym: &Simple,
        dir: Option<&Simple>,
        ex: Option<&[bool]>,
        mem: &mut Mem<'_>,
        sched: &Sched,
    ) -> Result<Oriented, Error> {
        let mut pace = Pace::new(sched);
        let out = |v: usize| ex.is_some_and(|ex| ex[v]);
        let n = sym.len();
        // The degrees, the node of each rank, and the sort's second array,
        // then the ranks.
        mem.grow(n * 3 * size_of::<usize>())?;
        let degree: Vec<usize> = (0..n).map(|v| sym.of(v).len()).collect();
        let mut node: Vec<usize> = (0..n).collect();
        if !sort_paced(&mut node, &mut pace, |a, b| {
            (degree[*a], *a).cmp(&(degree[*b], *b))
        }) {
            sched.status()?;
        }
        drop(degree);
        let mut rank = vec![0usize; n];
        for (i, v) in node.iter().enumerate() {
            rank[*v] = i;
        }
        let mut b = RunCsr::new(mem, n, true, Equal::Sum);
        let mut seq = 0u64;
        for v in 0..n {
            pace.step(1)?;
            if out(v) {
                continue;
            }
            if let Some(dir) = dir {
                for u in dir.of(v) {
                    pace.step(1)?;
                    if out(u) {
                        continue;
                    }
                    let (rv, ru) = (rank[v], rank[u]);
                    if rv < ru {
                        b.push(mem, rv, ru, seq, UP)?;
                    } else {
                        b.push(mem, ru, rv, seq, DOWN)?;
                    }
                    seq += 1;
                }
            } else {
                for u in sym.of(v) {
                    pace.step(1)?;
                    if rank[v] < rank[u] && !out(u) {
                        b.push(mem, rank[v], rank[u], seq, UP | DOWN)?;
                        seq += 1;
                    }
                }
            }
        }
        if let Some(dir) = dir {
            dir.check()?;
        }
        sym.check()?;
        Ok(Oriented {
            up: Derived::new(b.finish(mem)?, sym.sticky()),
            node,
        })
    }

    /// The triangles of each node, found once each from its lowest rank
    /// `a`: for each `b` above `a`, the ranks `c` above `b` in both rows
    /// (GAP `tc.cc` `OrderedCount`, BSD-3-Clause, written here; module
    /// documentation). Each
    /// counts once per node, or, if `directed`, by the edges joining the
    /// node's two partners in the triangle (one per direction): the ordered
    /// pairs of Graphalytics' coefficient.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`]; the scheduler's errors; the read errors.
    fn triangles(&self, r: &mut Run<'_, '_>, directed: bool) -> Result<Vec<u64>, Error> {
        let n = self.node.len();
        r.mem.grow(n * size_of::<AtomicU64>())?;
        let t: Vec<AtomicU64> = (0..n).map(|_| AtomicU64::new(0)).collect();
        // Each worker holds the row of its current `a`, read once instead of
        // once per `b`, and the row of the current `b`, each read by whole
        // blocks (`Derived::row_into`): entries and payloads of at most the
        // longest row, twice.
        let widest = (0..n).map(|a| self.up.of(a).len()).max().unwrap_or(0);
        r.sched
            .reduce_workers(r.mem, 0, widest * 4 * size_of::<u64>())?;
        let weight = |f: u64| {
            if directed {
                u64::from(f & UP != 0) + u64::from(f & DOWN != 0)
            } else {
                1
            }
        };
        let sched = r.sched;
        sched.map(|_, range| {
            let mut pace = Pace::new(sched);
            let mut a_cols: Vec<u64> = Vec::with_capacity(widest);
            let mut a_pays: Vec<u64> = Vec::with_capacity(widest);
            let mut b_cols: Vec<u64> = Vec::with_capacity(widest);
            let mut b_pays: Vec<u64> = Vec::with_capacity(widest);
            for a in range {
                self.up.row_into(a, &mut a_cols, &mut a_pays);
                if !pace.go(1 + a_cols.len()) {
                    return;
                }
                let mut own = 0u64;
                for (i, (&b, &fab)) in a_cols.iter().zip(&a_pays).enumerate() {
                    let b = b as usize;
                    // The last `b` has no `c` left to match.
                    if i + 1 < a_cols.len() {
                        self.up.row_into(b, &mut b_cols, &mut b_pays);
                    } else {
                        b_cols.clear();
                    }
                    // The third nodes, for a trace only: a run under the
                    // memory check allocates nothing per triangle.
                    #[cfg(test)]
                    let mut each = super::trace::on().then(Vec::new);
                    // The merge visits each entry of both rows at most once.
                    if !pace.go(1 + a_cols.len() - i + b_cols.len()) {
                        return;
                    }
                    // Both rows ascend: a merge.
                    let (mut x, mut y) = (i + 1, 0);
                    while x < a_cols.len() && y < b_cols.len() {
                        let (c, d) = (a_cols[x], b_cols[y]);
                        match c.cmp(&d) {
                            std::cmp::Ordering::Less => x += 1,
                            std::cmp::Ordering::Greater => y += 1,
                            std::cmp::Ordering::Equal => {
                                let (c, fac, fbc) = (c as usize, a_pays[x], b_pays[y]);
                                #[cfg(test)]
                                if let Some(e) = &mut each {
                                    e.push(self.node[c]);
                                }
                                own += weight(fbc);
                                // Relaxed: counts read after the scope's
                                // join.
                                t[self.node[b]].fetch_add(weight(fac), Ordering::Relaxed);
                                t[self.node[c]].fetch_add(weight(fab), Ordering::Relaxed);
                                x += 1;
                                y += 1;
                            }
                        }
                    }
                    trace!(
                        "tri",
                        "{} {} {:?}",
                        self.node[a],
                        self.node[b],
                        each.take().unwrap_or_default()
                    );
                }
                t[self.node[a]].fetch_add(own, Ordering::Relaxed);
            }
        })?;
        self.up.check()?;
        Ok(t.into_iter().map(AtomicU64::into_inner).collect())
    }
}

fn run_triangle_count(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => triangle_count(p, r))
}

fn triangle_count<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let ex = excluded(p, r)?;
    let s = kernels::simple(p, r.mem)?;
    let t = triangle_counts(&s, &ex, r)?;
    let mut rows = OutRows::new();
    for (v, c) in t.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c)])?;
    }
    let global = t.iter().filter(|c| **c > 0).sum::<i64>() / 3;
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("globalTriangleCount", Value::Int(global)),
            ("nodeCount", Value::Int(p.node_count() as i64)),
        ],
    })
}

fn run_triangles(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => triangles(p, r))
}

fn triangles<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let ex = excluded(p, r)?;
    let s = kernels::simple(p, r.mem)?;
    let mut rows = OutRows::new();
    let sched = r.sched;
    // The number of triangles is bounded by m^1.5 only: each block spools
    // its rows.
    sched.map_spooled(r.mem, &mut rows, |_, range, out| {
        let mut pace = Pace::new(sched);
        for a in range {
            if ex[a] {
                continue;
            }
            let na = s.of(a);
            for (i, b) in na.iter().enumerate() {
                if !pace.go(1) {
                    return Ok(());
                }
                if b <= a || ex[b] {
                    continue;
                }
                let nb = s.of(b);
                for c in na.from(i + 1) {
                    if !pace.go(1) {
                        return Ok(());
                    }
                    if !ex[c] && nb.contains(c) {
                        out.emit(&[id_value(p, a), id_value(p, b), id_value(p, c)])?;
                    }
                }
            }
        }
        Ok(())
    })?;
    s.check()?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_local_clustering(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => local_clustering(p, r))
}

fn local_clustering<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    if r.cfg.graphalytics() {
        if r.cfg.has("triangleCountProperty") {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: semantics GRAPHALYTICS does not take triangleCountProperty",
            ));
        }
        let lcc = directed_clustering(p, r)?;
        return clustering_rows(p, r, &lcc);
    }
    let s = kernels::simple(p, r.mem)?;
    let t: Vec<f64> = if r.cfg.has("triangleCountProperty") {
        p.node_values(0, r.mem)?
    } else {
        let up = Oriented::of(&s, None, None, r.mem, r.sched)?;
        up.triangles(r, false)?
            .into_iter()
            .map(|c| c as f64)
            .collect()
    };
    let mut lcc = r.mem.vec(n, 0.0f64)?;
    r.sched.fill(&mut lcc, |_, range, out| {
        for (o, v) in out.iter_mut().zip(range) {
            let tv = t[v];
            let looped = p.out(v).any(|(w, _)| w.index() == v);
            let d = (s.of(v).len() + usize::from(looped)) as f64;
            *o = if tv.is_nan() || tv == -1.0 {
                f64::NAN
            } else if tv == 0.0 {
                0.0
            } else {
                tv * 2.0 / (d * (d - 1.0))
            };
            trace!("lcc", "{v} {tv:?} {d:?} {:?}", *o);
        }
    })?;
    clustering_rows(p, r, &lcc)
}

/// The coefficients of `semantics: 'GRAPHALYTICS'` (module documentation).
fn directed_clustering<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
) -> Result<Vec<f64>, Error> {
    let both = kernels::simple_undirected(p, r.mem)?;
    // Under `UNDIRECTED` the outgoing rows are `both`'s: every pair is an
    // edge both ways.
    let up = if p.orientation == Orientation::Undirected {
        Oriented::of(&both, None, None, r.mem, r.sched)?
    } else {
        let out = kernels::simple(p, r.mem)?;
        Oriented::of(&both, Some(&out), None, r.mem, r.sched)?
    };
    let t = up.triangles(r, true)?;
    drop(up);
    let mut lcc = r.mem.vec(p.node_count(), 0.0f64)?;
    r.sched.fill(&mut lcc, |_, range, o| {
        for (x, v) in o.iter_mut().zip(range) {
            let d = both.of(v).len();
            let t = t[v];
            *x = if d < 2 {
                0.0
            } else {
                t as f64 / (d as f64 * (d as f64 - 1.0))
            };
            trace!("lcc", "{v} {t} {d} {:?}", *x);
        }
    })?;
    Ok(lcc)
}

/// The rows and summary of ALG-121 from the coefficients `lcc`.
fn clustering_rows<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    lcc: &[f64],
) -> Result<Output, Error> {
    let n = p.node_count();
    let mut rows = OutRows::new();
    for (v, x) in lcc.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Float(*x)])?;
    }
    let average = if n == 0 {
        0.0
    } else {
        lcc.iter().sum::<f64>() / n as f64
    };
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("averageClusteringCoefficient", Value::Float(average)),
            ("nodeCount", Value::Int(n as i64)),
        ],
    })
}

fn run_eccentricity(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => eccentricity(p, r))
}

/// graphalgs's breadth-first distances from `s`: infinity where `s` does
/// not reach.
///
/// # Errors
///
/// The status check's error.
fn bfs_distances<I: Ix>(
    p: &DiskProjection<I>,
    s: usize,
    pace: &mut Pace<&Sched>,
) -> Result<Vec<f64>, Error> {
    let mut dist = vec![f64::INFINITY; p.node_count()];
    let mut queue = VecDeque::with_capacity(p.node_count());
    dist[s] = 0.0;
    queue.push_back(s);
    while let Some(v) = queue.pop_front() {
        pace.step(1)?;
        for (w, _) in p.out(v) {
            pace.step(1)?;
            let w = w.index();
            if dist[w].is_infinite() {
                dist[w] = dist[v] + 1.0;
                queue.push_back(w);
            }
        }
    }
    Ok(dist)
}

/// petgraph's `bellman_ford` (module documentation): the distances from
/// `s`, infinite where `s` does not reach, or 22N11 for a negative cycle.
///
/// # Errors
///
/// That error; the status check's.
fn bellman_ford<I: Ix>(
    p: &DiskProjection<I>,
    s: usize,
    pace: &mut Pace<&Sched>,
) -> Result<Vec<f64>, Error> {
    let n = p.node_count();
    let mut dist = vec![f64::INFINITY; n];
    dist[s] = 0.0;
    for _ in 1..n {
        let mut changed = false;
        for i in 0..n {
            pace.step(1)?;
            for (j, _, w) in p.out_w(i, true) {
                pace.step(1)?;
                let j = j.index();
                if dist[i] + w < dist[j] {
                    dist[j] = dist[i] + w;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    for i in 0..n {
        pace.step(1)?;
        for (j, _, w) in p.out_w(i, true) {
            pace.step(1)?;
            if dist[i] + w < dist[j.index()] {
                return Err(Error::new(
                    codes::C22N11,
                    "invalid argument: the projection holds a negative cycle",
                ));
            }
        }
    }
    Ok(dist)
}

fn eccentricity<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let weighted = r.cfg.has("relationshipWeightProperty");
    super::paths::numeric(p, weighted)?;
    r.mem.grow(4 * n * size_of::<f64>())?;
    let mut ecc = Vec::with_capacity(n);
    let mut pace = Pace::new(r.sched);
    for v in 0..n {
        // The distances are filled, then read: two passes over them.
        pace.step(1 + n / 4)?;
        let dist = if weighted {
            bellman_ford(p, v, &mut pace)?
        } else {
            bfs_distances(p, v, &mut pace)?
        };
        trace!("dist", "{v} {dist:?}");
        ecc.push(dist.into_iter().fold(0.0f64, f64::max));
    }
    let mut rows = OutRows::new();
    for (v, e) in ecc.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Float(*e)])?;
    }
    let diameter = ecc.iter().copied().fold(0.0f64, f64::max);
    let radius = ecc.iter().copied().fold(f64::INFINITY, f64::min);
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("diameter", Value::Float(diameter)),
            ("radius", Value::Float(if n == 0 { 0.0 } else { radius })),
        ],
    })
}

fn run_girth(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => girth(p, r))
}

/// The length of the shortest cycle (module documentation), infinite
/// without one. `pace` stopping makes the answer meaningless.
fn girth_of<I: Ix, G: Gate>(p: &DiskProjection<I>, pace: &mut Pace<G>) -> f64 {
    const NONE: usize = usize::MAX;
    let n = p.node_count();
    let undirected = p.orientation == Orientation::Undirected;
    let mut best = usize::MAX;
    let mut depth = vec![NONE; n];
    let mut tree = vec![NONE; n];
    let mut queue = VecDeque::with_capacity(n);
    for s in 0..n {
        if !pace.go(1 + n / 4) {
            return f64::NAN;
        }
        depth.fill(NONE);
        tree.fill(NONE);
        depth[s] = 0;
        queue.clear();
        queue.push_back(s);
        while let Some(v) = queue.pop_front() {
            // An edge at `v` closes no cycle shorter than `2 depth(v)`
            // edges (undirected: its other end is at least one level
            // up) or `depth(v) + 1` (directed).
            let floor = if undirected {
                2 * depth[v]
            } else {
                depth[v] + 1
            };
            if floor >= best {
                break;
            }
            for (w, _) in p.out(v) {
                if !pace.go(1) {
                    return f64::NAN;
                }
                let w = w.index();
                if undirected {
                    // Tree edges, parallel copies included, close no cycle.
                    if w != v && (tree[v] == w || tree[w] == v) {
                        continue;
                    }
                    if depth[w] == NONE {
                        depth[w] = depth[v] + 1;
                        tree[w] = v;
                        queue.push_back(w);
                    } else {
                        best = best.min(depth[v] + depth[w] + 1);
                    }
                } else if w == s {
                    best = best.min(depth[v] + 1);
                } else if depth[w] == NONE {
                    depth[w] = depth[v] + 1;
                    queue.push_back(w);
                }
            }
        }
        trace!("girth", "{s} {}", if best == usize::MAX { 0 } else { best });
        if best == 1 {
            break;
        }
    }
    if best == usize::MAX {
        f64::INFINITY
    } else {
        best as f64
    }
}

fn girth<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    r.mem.grow(4 * p.node_count() * size_of::<usize>())?;
    let g = girth_of(p, &mut Pace::new(r.sched));
    r.sched.status()?;
    let mut rows = OutRows::new();
    r.emit(&mut rows, vec![Value::Float(g)])?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_laplacian(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => laplacian(p, r))
}

/// graphalgs's `laplacian_matrix` over the projection (module
/// documentation).
///
/// # Errors
///
/// The status check's error.
fn laplacian_of<I: Ix>(
    p: &DiskProjection<I>,
    weighted: bool,
    pace: &mut Pace<&Sched>,
) -> Result<DMatrix<f64>, Error> {
    let n = p.node_count();
    let mut kirch = DMatrix::from_element(n, n, 0.0f64);
    let mut diagonal = vec![0.0f64; n];
    for i in 0..n {
        pace.step(1)?;
        for (j, _, cost) in p.out_w(i, weighted) {
            pace.step(1)?;
            let j = j.index();
            if i == j {
                continue;
            }
            trace!("cell", "{i} {j} {cost:?}");
            kirch[(i, j)] -= cost;
            diagonal[i] += cost;
        }
    }
    for (i, d) in diagonal.into_iter().enumerate() {
        kirch[(i, i)] = d;
    }
    Ok(kirch)
}

fn laplacian<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    r.mem
        .grow(n.saturating_mul(n).saturating_mul(size_of::<f64>()) + n * size_of::<f64>())?;
    // One row of the result.
    r.mem.grow(list_row_bytes(n))?;
    let weighted = r.cfg.has("relationshipWeightProperty");
    let mut pace = Pace::new(r.sched);
    let m = laplacian_of(p, weighted, &mut pace)?;
    let mut rows = OutRows::new();
    for i in 0..n {
        pace.step(1 + n)?;
        let values: Vec<Value> = m.row(i).iter().map(|x| Value::Float(*x)).collect();
        r.emit(&mut rows, vec![id_value(p, i), Value::List(values.into())])?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

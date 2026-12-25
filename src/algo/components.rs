//! The components and connectivity family (rmp #67): ALG-083 weakly
//! connected components, ALG-084 connected components, ALG-085 strongly
//! connected components, ALG-086 condensation, ALG-089 biconnected
//! components, ALG-090 articulation points, ALG-091 bridges, ALG-093
//! k-core decomposition. 083 and 093 are parallel; the others run on one
//! worker.
//!
//! * **083** (parallel): minimum-label rounds. Each round reads the last
//!   round's labels only: a node takes the smallest label of itself and
//!   its neighbours over both directions of every edge, then the label of
//!   that label (pointer jumping). Labels never exceed the node's index
//!   and are always indexes of the same component, so the rounds end with
//!   every node labelled by the smallest index of its component, at every
//!   `concurrency`. References: Kùzu @ `89f0263cc7a1`
//!   `extension/algo/src/function/weakly_connected_components.cpp` and
//!   NetworKit @ `5f03e17cec09` `components/ParallelConnectedComponents.cpp`
//!   propagate the minimum label by rounds; LAGraph @ `7543de1f3103`
//!   `LG_CC_FastSV6.c` adds the pointer jumping (FastSV); GDS @
//!   `417d7ecf973d` `wcc/` links a concurrent union-find with CAS (GPL,
//!   studied only), whose result depends on thread timing only through
//!   the identifiers. lpg keeps the rounds (MIT and BSD methods, written
//!   here) because a round reads a fixed array. GDS's rules are kept:
//!   with a `threshold` above 0 only edges heavier than it join nodes, so
//!   an edge without the property, whose weight is NaN, joins none
//!   (measured on GDS 2026.09.0, rmp #473), and
//!   `relationshipWeightProperty` must be given; with a `threshold` of 0,
//!   the default, every edge joins its nodes, whatever its weight; with `seedProperty`
//!   a component's identifier is the smallest non-negative seed of its
//!   nodes, and a component without one takes the next identifier above
//!   the largest seed (`HugeAtomicDisjointSetStruct.java` `setIdOf`,
//!   `union` by minimum). Without seeds the identifier is the smallest
//!   node index of the component; `consecutiveIds` numbers the
//!   components 0, 1, … in the order of their smallest node.
//! * **084** calls petgraph 0.8.3's `UnionFind` over every edge of the
//!   undirected projection (`unionfind.rs`; petgraph's
//!   `connected_components`, `mod.rs:136`, returns only the count); the
//!   identifier is the smallest node index of the component.
//! * **085** is petgraph's `TarjanScc` (Pearce's one-pass variant of
//!   Tarjan's algorithm, 0.8.3 @ `162903562ce5`
//!   `src/algo/scc/tarjan_scc.rs:54-133`, MIT, licence text in
//!   [`super::projection`]) ported to an explicit stack ([`scc_labels`],
//!   rmp #222): petgraph's `visit` recurses once per depth-first level, so
//!   a long path overflowed the thread's stack and aborted the process.
//!   Each frame keeps its node, the number of its edges already read and
//!   whether it is still a local root; a frame resumes its edges where it
//!   stopped ([`super::projection::DiskProjection::out_from`]), so the
//!   edges are read once more per tree edge at most. Petgraph's iterative
//!   `kosaraju_scc` was not used: it reads every edge in both directions
//!   and its stack holds an entry per edge. Identifiers as 084.
//! * **086** follows petgraph's `condensation` with `make_acyclic`
//!   (`mod.rs:477`, MIT, licence text in [`super::projection`]): the
//!   components of 085's search, one edge between two components however
//!   many edges join them, no self-loop. Modified: components numbered in
//!   the order of their smallest node; the result is the rows, not a
//!   graph.
//! * **089** is Hopcroft and Tarjan's edge-stack depth-first search on
//!   the simple undirected graph ([`super::kernels::Simple`]), as
//!   rustworkx-core @ `25398ab47f66` `connectivity/biconnected.rs` and
//!   NetworkX `components/biconnected.py` compute it; written here. One
//!   row per edge: MAGE's columns `bcc_id`, `node_from`, `node_to`
//!   (`biconnected_components_module.cpp`), parallel edges once.
//! * **090, 091** run GDS's low-link depth-first search
//!   (`articulationpoints/ArticulationPoints.java`, `bridges/Bridges.java`,
//!   studied): a node's first edge back to its parent is the tree edge,
//!   so a parallel edge to the parent is a back edge and the pair is no
//!   bridge. petgraph's `bridges` skips every edge to the parent
//!   (`bridges.rs:83`) and reports both parallel edges as bridges, so it
//!   is not called. `resultingComponents` holds the `count`, `max` and
//!   `min` of the sizes of the pieces the node's component falls into
//!   without it, and `remainingSizes` the sizes of the two sides of a
//!   bridge, `from`'s first (both measured on GDS 2026.09.0, rmp #67:
//!   karate node 0 gives 3 pieces of 27 to 1 nodes, bridge 0–11 `[33,
//!   1]`). The write mode of 090 sets 1 on articulation points and 0 on
//!   the other nodes, as GDS does (measured).
//! * **093** (parallel): synchronous peeling. A round removes every node
//!   whose remaining degree is at most the level `k`, found by blocks,
//!   and lowers its neighbours' degrees by the number of edges to removed
//!   nodes (integers, so the merge order does not matter); when no node
//!   is left at level `k` the level rises to the smallest remaining
//!   degree. A node's core value is the level at which it is removed.
//!   Degrees are those of the undirected projection, parallel edges
//!   counted and a self-loop twice, as GDS's (`kcore/KCoreDecomposition
//!   .java`, measured on zipf60 and uniform60, rmp #67). GDS removes a
//!   level's cascade inside one parallel phase with atomic counters;
//!   rustworkx-core `connectivity/core_number.rs` and NetworKit
//!   `centrality/CoreDecomposition.cpp` peel in bucket order; the rounds
//!   here give the same core values at every `concurrency`.

use std::sync::Arc;

use petgraph::unionfind::UnionFind;

use super::config::{Def, Key, NODE_WRITE, Ty};
use super::derived::Derived;
use super::kernels::{self, id_value};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, RunCsr, with_projection};
use super::sched::{Pace, Sched};
use super::{Entry, NODE_WRITE_COLUMNS, OutRows, Output, Run, WriteKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::array::Equal;
use crate::types::Value;

const WEIGHT: Key = Key::new("relationshipWeightProperty", Ty::Str, Def::Absent);
const CONSECUTIVE: Key = Key::new("consecutiveIds", Ty::Bool, Def::Bool(false));

/// GDS's ComponentWrite columns (`algorithm-entries.md`).
const COMPONENT_WRITE: &[&str] = &[
    "componentCount",
    "componentDistribution",
    "preProcessingMillis",
    "computeMillis",
    "postProcessingMillis",
    "writeMillis",
    "nodePropertiesWritten",
    "configuration",
];

const COMPONENT_ROWS: &[&str] = &["nodeId", "componentId"];

/// ALG-083: `gds.wcc.stream`, `.write`.
pub(crate) const WCC: Entry = Entry {
    algs: &[83],
    stream: "gds.wcc.stream",
    write: Some("gds.wcc.write"),
    keys: &[
        Key::new("seedProperty", Ty::Str, Def::Absent),
        Key::new(
            "threshold",
            Ty::Float {
                min: 0.0,
                max: f64::INFINITY,
                max_open: false,
            },
            Def::Float(0.0),
        ),
        CONSECUTIVE,
        Key::new("forceSeedOptimization", Ty::Bool, Def::Bool(false)),
        WEIGHT,
    ],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    node_props: &["seedProperty"],
    stream_columns: COMPONENT_ROWS,
    write_columns: COMPONENT_WRITE,
    run: run_wcc,
    ..Entry::BASE
};

/// ALG-084: `gds.connectedComponents.stream`, `.write`.
pub(crate) const CONNECTED: Entry = Entry {
    algs: &[84],
    stream: "gds.connectedComponents.stream",
    write: Some("gds.connectedComponents.write"),
    undirected: true,
    stream_columns: COMPONENT_ROWS,
    write_columns: NODE_WRITE_COLUMNS,
    run: run_connected,
    ..Entry::BASE
};

/// ALG-085: `gds.scc.stream`, `.write`.
pub(crate) const SCC: Entry = Entry {
    algs: &[85],
    stream: "gds.scc.stream",
    write: Some("gds.scc.write"),
    keys: &[CONSECUTIVE],
    stream_columns: COMPONENT_ROWS,
    write_columns: COMPONENT_WRITE,
    run: run_scc,
    ..Entry::BASE
};

/// ALG-086: `gds.condensation.stream`, `.write`.
pub(crate) const CONDENSATION: Entry = Entry {
    algs: &[86],
    stream: "gds.condensation.stream",
    write: Some("gds.condensation.write"),
    stream_columns: &["componentId", "nodeIds", "successorComponentIds"],
    write_columns: NODE_WRITE_COLUMNS,
    run: run_condensation,
    write_keys: NODE_WRITE,
    write_kind: WriteKind::NodeList { ids: 1, value: 0 },
    ..Entry::BASE
};

/// ALG-089: `biconnected_components.get` (MAGE; no write mode).
pub(crate) const BICONNECTED: Entry = Entry {
    algs: &[89],
    stream: "biconnected_components.get",
    undirected: true,
    stream_columns: &["bcc_id", "node_from", "node_to"],
    run: run_biconnected,
    ..Entry::BASE
};

/// ALG-090: `gds.articulationPoints.stream`, `.write`.
pub(crate) const ARTICULATION_POINTS: Entry = Entry {
    algs: &[90],
    stream: "gds.articulationPoints.stream",
    write: Some("gds.articulationPoints.write"),
    undirected: true,
    stream_columns: &["nodeId", "resultingComponents"],
    write_columns: &[
        "articulationPointCount",
        "nodePropertiesWritten",
        "writeMillis",
        "computeMillis",
        "configuration",
    ],
    run: run_articulation_points,
    ..Entry::BASE
};

/// ALG-091: `gds.bridges.stream`.
pub(crate) const BRIDGES: Entry = Entry {
    algs: &[91],
    stream: "gds.bridges.stream",
    undirected: true,
    stream_columns: &["from", "to", "remainingSizes"],
    run: run_bridges,
    ..Entry::BASE
};

/// ALG-093: `gds.kcore.stream`, `.write`.
pub(crate) const KCORE: Entry = Entry {
    algs: &[93],
    stream: "gds.kcore.stream",
    write: Some("gds.kcore.write"),
    parallel: true,
    undirected: true,
    stream_columns: &["nodeId", "coreValue"],
    write_columns: &[
        "nodePropertiesWritten",
        "degeneracy",
        "preProcessingMillis",
        "computeMillis",
        "postProcessingMillis",
        "writeMillis",
        "configuration",
    ],
    run: run_kcore,
    ..Entry::BASE
};

/// `componentDistribution`: the component sizes' `min`, `max`, `mean`
/// and nearest-rank percentiles, with the keys GDS reports (measured),
/// from the size of each component, in any order.
fn component_distribution(mut xs: Vec<usize>) -> Value {
    if xs.is_empty() {
        return Value::Record(Vec::new().into());
    }
    xs.sort_unstable();
    let int = |x: usize| Value::Int(x as i64);
    let at = |q: f64| {
        let rank = (q / 100.0 * xs.len() as f64).ceil() as usize;
        int(xs[rank.clamp(1, xs.len()) - 1])
    };
    let f = |k: &str, v: Value| (Arc::<str>::from(k), v);
    let mut fields = vec![
        f("min", int(xs[0])),
        f("max", int(xs[xs.len() - 1])),
        f(
            "mean",
            Value::Float(xs.iter().sum::<usize>() as f64 / xs.len() as f64),
        ),
    ];
    for (k, q) in [
        ("p1", 1.0),
        ("p5", 5.0),
        ("p10", 10.0),
        ("p25", 25.0),
        ("p50", 50.0),
        ("p75", 75.0),
        ("p90", 90.0),
        ("p95", 95.0),
        ("p99", 99.0),
        ("p999", 99.9),
    ] {
        fields.push(f(k, at(q)));
    }
    Value::Record(fields.into())
}

/// Renumbers `ids` (a component identifier per node) 0, 1, … in the order
/// of each component's first node (`consecutiveIds`). Reserves an order of
/// the nodes and two vectors of one entry per component first.
fn consecutive(r: &mut Run<'_, '_>, ids: &mut [usize]) -> Result<(), Error> {
    let n = ids.len();
    // The nodes by (component, node): the first of each run is the
    // component's first node.
    let mut order = r.mem.vec(n, 0usize)?;
    for (i, o) in order.iter_mut().enumerate() {
        *o = i;
    }
    order.sort_unstable_by_key(|&v| (ids[v], v));
    let mut c = 0;
    let mut prev = None;
    for i in 0..n {
        let v = order[i];
        if prev != Some(ids[v]) {
            prev = Some(ids[v]);
            order[c] = v;
            c += 1;
        }
    }
    order.truncate(c);
    // `order[k]`: the first node of the k-th component in identifier
    // order. Its new number is its rank among the first nodes.
    let mut by_first = r.mem.vec(c, 0usize)?;
    for (i, k) in by_first.iter_mut().enumerate() {
        *k = i;
    }
    by_first.sort_unstable_by_key(|&k| order[k]);
    let mut number = r.mem.vec(c, 0usize)?;
    for (i, &k) in by_first.iter().enumerate() {
        number[k] = i;
    }
    // `by_first` becomes each component's identifier, in identifier order.
    for (key, &f) in by_first.iter_mut().zip(&order) {
        *key = ids[f];
    }
    let keys = by_first;
    let mut pace = Pace::new(r.sched);
    for x in ids.iter_mut() {
        pace.step(1)?;
        *x = number[keys.partition_point(|&d| d < *x)];
    }
    Ok(())
}

/// The `(nodeId, componentId)` rows of `ids`, one component identifier
/// per node, and the ComponentWrite summary values. With
/// `consecutiveIds`, components are numbered 0, 1, … in the order of
/// their first node ([`consecutive`]). Once the rows are spooled, `ids` is
/// sorted and each run of one identifier replaced, in place, by its
/// length: the summary needs no vector of its own (rmp #132).
fn component_rows<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    mut ids: Vec<usize>,
) -> Result<Output, Error> {
    if r.cfg.has("consecutiveIds") && r.cfg.bool("consecutiveIds") {
        consecutive(r, &mut ids)?;
    }
    let mut rows = OutRows::new();
    for (v, c) in ids.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c as i64)])?;
    }
    ids.sort_unstable();
    let n = ids.len();
    let (mut c, mut i) = (0, 0);
    while i < n {
        let mut j = i + 1;
        while j < n && ids[j] == ids[i] {
            j += 1;
        }
        // `c <= i`: the sizes overwrite identifiers already counted.
        ids[c] = j - i;
        c += 1;
        i = j;
    }
    ids.truncate(c);
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("componentCount", Value::Int(c as i64)),
            ("componentDistribution", component_distribution(ids)),
        ],
    })
}

fn run_wcc(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => wcc(p, r))
}

/// The labels of ALG-083's rounds (module documentation) and the number
/// of rounds.
pub(crate) fn wcc_labels<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    threshold: Option<f64>,
) -> Result<(Vec<usize>, usize), Error> {
    let n = p.node_count();
    let mut labels = r.mem.vec(n, 0usize)?;
    for (v, l) in labels.iter_mut().enumerate() {
        *l = v;
    }
    let mut next = r.mem.vec(n, 0usize)?;
    // A missing weight is NaN, which is above no threshold.
    let keep = |slot: usize| threshold.is_none_or(|t| p.edge_prop(0, slot) > t);
    let mut rounds = 0;
    loop {
        rounds += 1;
        let prev = &labels;
        let changed = r.sched.fill(&mut next, |_, range, out| {
            let mut changed = false;
            for (o, v) in out.iter_mut().zip(range) {
                let mut m = prev[v];
                for (t, slot) in p.forward(v).chain(p.reverse(v)) {
                    if keep(slot) {
                        m = m.min(prev[t.index()]);
                    }
                }
                changed |= m != prev[v];
                *o = m;
            }
            changed
        })?;
        let mid = &next;
        let jumped = r.sched.fill(&mut labels, |_, range, out| {
            let mut changed = false;
            for (o, v) in out.iter_mut().zip(range) {
                let j = mid[mid[v]];
                changed |= j != mid[v];
                *o = j;
            }
            changed
        })?;
        trace!(
            "round",
            "{rounds} min {:?} jump {:?}",
            &next[..],
            &labels[..]
        );
        if !changed.contains(&true) && !jumped.contains(&true) {
            break;
        }
        r.mem.check_now()?;
    }
    Ok((labels, rounds))
}

fn wcc<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let threshold = Some(r.cfg.float("threshold")).filter(|t| *t > 0.0);
    if threshold.is_some() && !r.cfg.has("relationshipWeightProperty") {
        // As GDS: it would have no effect (rmp #480).
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: threshold needs relationshipWeightProperty",
        ));
    }
    let (labels, rounds) = wcc_labels(p, r, threshold)?;
    #[cfg(test)]
    if let Some(k) = &r.sched.probe {
        super::sched::probe::record_rounds(k, "wcc", rounds);
    }
    let _ = rounds;
    // The component identifiers are written over the labels, in their
    // buffer (rmp #132); seeds and fresh identifiers are non-negative.
    let mut ids = labels;
    if r.cfg.has("seedProperty") {
        let n = p.node_count();
        let seed = |v: usize| {
            let x = p.node_prop(0, v);
            (x.is_finite() && x >= 0.0).then_some(x as i64)
        };
        let mut pace = Pace::new(r.sched);
        let mut max = -1;
        for v in 0..n {
            pace.step(1)?;
            max = max.max(seed(v).unwrap_or(-1));
        }
        // By root (a label is a node index): `NOT_ROOT`, `UNSEEDED` for a
        // root none of whose nodes has a seed, or the smallest seed.
        const NOT_ROOT: i64 = -2;
        const UNSEEDED: i64 = -1;
        let mut by_root = r.mem.vec(n, NOT_ROOT)?;
        for (v, l) in ids.iter().enumerate() {
            pace.step(1)?;
            let e = &mut by_root[*l];
            if *e == NOT_ROOT {
                *e = UNSEEDED;
            }
            if let Some(s) = seed(v) {
                *e = if *e == UNSEEDED { s } else { (*e).min(s) };
            }
        }
        // Unseeded components take fresh identifiers in ascending root
        // order.
        let mut fresh = max;
        for e in &mut by_root {
            if *e == UNSEEDED {
                fresh += 1;
                *e = fresh;
            }
        }
        for l in &mut ids {
            *l = by_root[*l] as usize;
        }
    }
    component_rows(p, r, ids)
}

fn run_connected(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => connected(p, r))
}

fn connected<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    // The union-find's parents (relabelled in place) and ranks, the
    // smallest member per representative and the identifiers.
    r.mem
        .grow(3 * n * size_of::<usize>() + n * size_of::<u8>())?;
    let mut uf = UnionFind::<usize>::new(n);
    let mut pace = Pace::new(r.sched);
    for v in 0..n {
        pace.step(1 + p.out_degree(v))?;
        for (w, _) in p.out(v) {
            let _merged = uf.union(v, w.index());
            trace!("union", "{v} {} {_merged}", w.index());
        }
    }
    let rep = uf.into_labeling();
    trace!("label", "{rep:?}");
    let mut smallest = vec![usize::MAX; n];
    for (v, c) in rep.iter().enumerate() {
        smallest[*c] = smallest[*c].min(v);
    }
    let ids: Vec<i64> = rep.iter().map(|c| smallest[*c] as i64).collect();
    let mut rows = OutRows::new();
    for (v, c) in ids.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c)])?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// The strongly connected components of the projection, each labelled
/// by its smallest node index, and the components themselves.
///
/// An undirected edge joins its ends both ways ([`super::projection`],
/// Undirected edges), so they are in one component.
///
/// Ported from petgraph 0.8.3 `TarjanScc::run` and `visit`
/// (`src/algo/scc/tarjan_scc.rs:54-133`; MIT, licence text in
/// [`super::projection`]): the same `rindex` values, component numbers
/// counting down from `usize::MAX` and stack, with the recursion of
/// `visit` replaced by frames (module documentation, rmp #222).
fn scc_labels<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Vec<Vec<usize>>, Error> {
    /// A node whose edges are being read: how many it has read, and
    /// whether no edge has yet reached a node of a smaller `rindex`.
    struct Frame {
        v: usize,
        read: usize,
        root: bool,
    }
    let n = p.node_count();
    // In words per node: `rindex` 1, the stack 1, the frames 3, and the
    // components: 3 per vector header and 1 per member; the rest is the
    // caller's (`condensation`'s numbers and rows).
    r.mem.grow(12 * n * size_of::<usize>())?;
    // 0: not visited; 1.. the visit index; from `usize::MAX` down: done,
    // the number of the node's component.
    let mut rindex = vec![0usize; n];
    let mut index = 1usize;
    let mut component = usize::MAX;
    let mut stack: Vec<usize> = Vec::with_capacity(n);
    let mut frames: Vec<Frame> = Vec::with_capacity(n);
    let mut comps: Vec<Vec<usize>> = Vec::with_capacity(n);
    let mut pace = Pace::new(r.sched);
    for start in 0..n {
        if rindex[start] != 0 {
            continue;
        }
        rindex[start] = index;
        index += 1;
        frames.push(Frame {
            v: start,
            read: 0,
            root: true,
        });
        while let Some(f) = frames.last_mut() {
            let v = f.v;
            // The next edge to a node not yet visited, if any; the others
            // lower `rindex[v]` as petgraph's loop does after a return.
            let mut next = None;
            let before = f.read;
            for (w, _) in p.out_from(v, f.read) {
                let w = w.index();
                f.read += 1;
                if rindex[w] == 0 {
                    next = Some(w);
                    break;
                }
                if rindex[w] < rindex[v] {
                    rindex[v] = rindex[w];
                    f.root = false;
                }
            }
            pace.step(1 + f.read - before)?;
            if let Some(w) = next {
                rindex[w] = index;
                index += 1;
                frames.push(Frame {
                    v: w,
                    read: 0,
                    root: true,
                });
                continue;
            }
            let root = f.root;
            frames.pop();
            if root {
                // The component of `v`: the stack's nodes from the last
                // one whose `rindex` is below `v`'s, then `v`, in
                // petgraph's order (`f(&stack[start..])` after pushing `v`).
                let start = stack
                    .iter()
                    .rposition(|&w| rindex[v] > rindex[w])
                    .map_or(0, |x| x + 1);
                let mut c = Vec::with_capacity(stack.len() - start + 1);
                c.extend_from_slice(&stack[start..]);
                c.push(v);
                stack.truncate(start);
                for &w in &c {
                    rindex[w] = component;
                }
                index -= c.len();
                component -= 1;
                trace!("scc", "{c:?}");
                c.sort_unstable();
                comps.push(c);
            } else {
                stack.push(v);
            }
            // The return to the caller's loop: `v`'s `rindex` lowers the
            // caller's, as after petgraph's recursive call.
            if let Some(parent) = frames.last_mut()
                && rindex[v] < rindex[parent.v]
            {
                rindex[parent.v] = rindex[v];
                parent.root = false;
            }
        }
    }
    p.check()?;
    comps.sort_unstable_by_key(|c| c[0]);
    Ok(comps)
}

fn run_scc(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => scc(p, r))
}

fn scc<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let comps = scc_labels(p, r)?;
    let mut ids = r.mem.vec(p.node_count(), 0usize)?;
    for c in &comps {
        for v in c {
            ids[*v] = c[0];
        }
    }
    component_rows(p, r, ids)
}

fn run_condensation(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => condensation(p, r))
}

fn condensation<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let comps = scc_labels(p, r)?;
    let n = p.node_count();
    let mut of = vec![0usize; n];
    for (i, c) in comps.iter().enumerate() {
        for v in c {
            of[*v] = i;
        }
    }
    // The component edges, deduplicated through one sort keyed `a ‖ b`
    // (design Q5 §5.6) instead of a list per component.
    let mut succ = RunCsr::new(r.mem, comps.len(), false, Equal::Dedupe);
    let mut seq = 0u64;
    for v in 0..n {
        r.mem.st.tick()?;
        for (w, _) in p.out(v) {
            r.mem.st.tick()?;
            let (a, b) = (of[v], of[w.index()]);
            if a != b {
                succ.push(r.mem, a, b, seq, 0)?;
                seq += 1;
            }
        }
    }
    p.check()?;
    let succ = Derived::new(succ.finish(r.mem)?, p.sticky_arc());
    let mut rows = OutRows::new();
    // A row takes no reservation of its own. Its two lists hold at most `n`
    // values together, as a component of `c` nodes leaves at most `n - c`
    // others. A value takes 48 bytes while its list is made (a vector, then
    // the `Arc`), or 24 with up to 27 of the row's encoding, whose buffer
    // doubles: 51 bytes per node. `scc_labels` reserved 96 and has kept 32,
    // and `of` takes 8.
    for (i, c) in comps.iter().enumerate() {
        let mut s: Vec<Value> = Vec::with_capacity(succ.of(i).len());
        s.extend(succ.of(i).iter().map(|x| Value::Int(x as i64)));
        trace!("succ", "{i} {:?}", succ.of(i).iter().collect::<Vec<_>>());
        let row = vec![
            Value::Int(i as i64),
            Value::List(c.iter().map(|v| id_value(p, *v)).collect::<Vec<_>>().into()),
            Value::List(s.into()),
        ];
        r.emit(&mut rows, row)?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_biconnected(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => biconnected(p, r))
}

/// The rows of the biconnected components of `p`: the edges of each, the
/// components in the order the search completes them (module
/// documentation). A component leaves the edge stack for the output at
/// once; its edges are the stack's from its first tree edge on.
fn biconnected<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    const NONE: usize = usize::MAX;
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    r.mem.grow(3 * n * size_of::<usize>())?;
    let mut pace = Pace::new(r.sched);
    let mut rows = OutRows::new();
    let mut count = 0;
    let mut disc = vec![NONE; n];
    let mut low = vec![0usize; n];
    let mut parent = vec![NONE; n];
    let mut time = 0;
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for root in 0..n {
        if disc[root] != NONE {
            continue;
        }
        disc[root] = time;
        low[root] = time;
        time += 1;
        r.mem.push(&mut stack, (root, 0))?;
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            pace.step(1)?;
            if let Some(w) = s.of(v).get(*next) {
                *next += 1;
                if w == parent[v] {
                    continue;
                }
                if disc[w] == NONE {
                    parent[w] = v;
                    disc[w] = time;
                    low[w] = time;
                    time += 1;
                    trace!("tree", "{v} {w}");
                    r.mem.push(&mut edges, (v, w))?;
                    r.mem.push(&mut stack, (w, 0))?;
                } else if disc[w] < disc[v] {
                    low[v] = low[v].min(disc[w]);
                    trace!("back", "{v} {w}");
                    r.mem.push(&mut edges, (v, w))?;
                }
            } else {
                stack.pop();
                let u = parent[v];
                if u != NONE {
                    low[u] = low[u].min(low[v]);
                    if low[v] >= disc[u] {
                        let from = edges.iter().rposition(|e| *e == (u, v)).unwrap_or(0);
                        trace!("comp", "{:?}", &edges[from..]);
                        for (a, b) in edges.drain(from..) {
                            r.emit(
                                &mut rows,
                                vec![
                                    Value::Int(count),
                                    Value::Node(p.id(a)),
                                    Value::Node(p.id(b)),
                                ],
                            )?;
                        }
                        count += 1;
                    }
                }
            }
        }
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// GDS's low-link depth-first search over the undirected projection
/// (module documentation): entry time, low value, parent, subtree size
/// and the root of each node's search tree.
pub(crate) struct LowLink {
    pub(crate) tin: Vec<usize>,
    pub(crate) low: Vec<usize>,
    pub(crate) parent: Vec<usize>,
    pub(crate) size: Vec<usize>,
    pub(crate) root: Vec<usize>,
}

/// [`LowLink`] of `p`: the first edge from a node back to its parent is
/// the tree edge; every other edge to a visited node is a back edge.
///
/// The sorted target lists are a derived CSR on disk (design Q5 §5.4);
/// the five arrays and the search's stack are node state.
///
/// # Errors
///
/// As [`super::derived::sorted_edges`]; the projection's read errors; the
/// status check's error.
fn low_link<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    sched: &Sched,
) -> Result<LowLink, Error> {
    const NONE: usize = usize::MAX;
    let n = p.node_count();
    let adj = super::derived::sorted_edges(p, mem)?;
    mem.grow(5 * n * size_of::<usize>())?;
    let mut ll = LowLink {
        tin: vec![NONE; n],
        low: vec![NONE; n],
        parent: vec![NONE; n],
        size: vec![1; n],
        root: vec![NONE; n],
    };
    let mut time = 0;
    let mut pace = Pace::new(sched);
    // (node, next neighbour position, parent edge skipped)
    let mut stack: Vec<(usize, usize, bool)> = Vec::new();
    for start in 0..n {
        if ll.tin[start] != NONE {
            continue;
        }
        ll.tin[start] = time;
        ll.low[start] = time;
        ll.root[start] = start;
        time += 1;
        mem.push(&mut stack, (start, 0, false))?;
        while let Some(&mut (v, ref mut next, ref mut skipped)) = stack.last_mut() {
            pace.step(1)?;
            if let Some(w) = adj.of(v).get(*next) {
                *next += 1;
                if w == ll.parent[v] && !*skipped {
                    *skipped = true;
                    trace!("skip", "{v} {w}");
                    continue;
                }
                if ll.tin[w] == NONE {
                    ll.parent[w] = v;
                    ll.tin[w] = time;
                    ll.low[w] = time;
                    ll.root[w] = start;
                    time += 1;
                    trace!("tree", "{v} {w}");
                    mem.push(&mut stack, (w, 0, false))?;
                } else {
                    ll.low[v] = ll.low[v].min(ll.tin[w]);
                    trace!("back", "{v} {w}");
                }
            } else {
                stack.pop();
                trace!("done", "{v} low {} size {}", ll.low[v], ll.size[v]);
                let pa = ll.parent[v];
                if pa != NONE {
                    ll.low[pa] = ll.low[pa].min(ll.low[v]);
                    ll.size[pa] += ll.size[v];
                }
            }
        }
    }
    adj.check()?;
    Ok(ll)
}

/// The pieces a node's removal leaves: how many, and the sum, the largest
/// and the smallest of their sizes.
#[derive(Clone, Default)]
struct Pieces {
    count: usize,
    sum: usize,
    max: usize,
    min: usize,
}

impl Pieces {
    fn add(&mut self, size: usize) {
        self.min = if self.count == 0 {
            size
        } else {
            self.min.min(size)
        };
        self.max = self.max.max(size);
        self.count += 1;
        self.sum += size;
    }
}

fn run_articulation_points(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => articulation_points(p, r))
}

fn articulation_points<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let ll = low_link(p, r.mem, r.sched)?;
    // The pieces each node's removal leaves.
    let mut pieces = r.mem.vec(n, Pieces::default())?;
    for c in 0..n {
        let v = ll.parent[c];
        if v == usize::MAX {
            continue;
        }
        if ll.root[v] == v || ll.low[c] >= ll.tin[v] {
            pieces[v].add(ll.size[c]);
        }
    }
    let mut rows = OutRows::new();
    let mut count = 0i64;
    for (v, piece) in pieces.iter_mut().enumerate() {
        let is_root = ll.root[v] == v;
        let ap = piece.count > usize::from(is_root);
        if !ap {
            if r.mode == super::AlgoMode::Write {
                r.emit(&mut rows, vec![id_value(p, v), Value::Int(0)])?;
            }
            continue;
        }
        count += 1;
        if !is_root {
            let rest = ll.size[ll.root[v]] - 1 - piece.sum;
            if rest > 0 {
                piece.add(rest);
            }
        }
        let value = if r.mode == super::AlgoMode::Write {
            Value::Int(1)
        } else {
            let f = |k: &str, x: usize| (Arc::<str>::from(k), Value::Int(x as i64));
            Value::Record(
                vec![
                    f("count", piece.count),
                    f("max", piece.max),
                    f("min", piece.min),
                ]
                .into(),
            )
        };
        r.emit(&mut rows, vec![id_value(p, v), value])?;
    }
    Ok(Output::Rows {
        rows,
        extra: vec![("articulationPointCount", Value::Int(count))],
    })
}

fn run_bridges(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => bridges(p, r))
}

fn bridges<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let ll = low_link(p, r.mem, r.sched)?;
    let mut rows = OutRows::new();
    for c in 0..n {
        let v = ll.parent[c];
        if v == usize::MAX || ll.low[c] <= ll.tin[v] {
            continue;
        }
        let total = ll.size[ll.root[c]];
        let sizes = vec![
            Value::Int((total - ll.size[c]) as i64),
            Value::Int(ll.size[c] as i64),
        ];
        r.emit(
            &mut rows,
            vec![id_value(p, v), id_value(p, c), Value::List(sizes.into())],
        )?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_kcore(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => kcore(p, r))
}

/// ALG-093's core values (module documentation) and its number of
/// peeling rounds.
pub(crate) fn core_values<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
) -> Result<(Vec<usize>, usize), Error> {
    const NONE: usize = usize::MAX;
    let n = p.node_count();
    let mut degree = r.mem.vec(n, 0usize)?;
    r.sched.fill(&mut degree, |_, range, out| {
        for (d, v) in out.iter_mut().zip(range) {
            *d = p.out_degree(v);
        }
    })?;
    let mut core = r.mem.vec(n, NONE)?;
    // `degree` and `core`; the nodes a round removes, by block and in one
    // list.
    r.mem.grow(4 * n * size_of::<usize>())?;
    // The bytes reserved for the edges a round removes.
    let mut lists = 0;
    let mut remaining = n;
    let mut k = 0usize;
    let mut rounds = 0;
    while remaining > 0 {
        let (deg, cr) = (&degree, &core);
        let parts = r.sched.map(|_, range| {
            let goes = |v: &usize| cr[*v] == NONE && deg[*v] <= k;
            let mut out = Vec::with_capacity(range.clone().filter(goes).count());
            out.extend(range.filter(goes));
            out
        })?;
        let mut removed: Vec<usize> = Vec::with_capacity(parts.iter().map(Vec::len).sum());
        removed.extend(parts.into_iter().flatten());
        if removed.is_empty() {
            k = r
                .sched
                .map(|_, range| {
                    range
                        .filter(|v| cr[*v] == NONE)
                        .map(|v| deg[v])
                        .min()
                        .unwrap_or(usize::MAX)
                })?
                .into_iter()
                .min()
                .unwrap_or(k);
            trace!("level", "{k}");
            continue;
        }
        rounds += 1;
        trace!("peel", "{k} {removed:?}");
        for v in &removed {
            core[*v] = k;
        }
        remaining -= removed.len();
        let cr = &core;
        let lowered = r.sched.map(|_, range| {
            let lo = removed.partition_point(|v| *v < range.start);
            let hi = removed.partition_point(|v| *v < range.end);
            let mut out = Vec::new();
            for v in &removed[lo..hi] {
                for (w, _) in p.out(*v) {
                    let w = w.index();
                    if cr[w] == NONE {
                        out.push(w);
                    }
                }
            }
            out
        })?;
        // One entry per edge from the round's nodes to a node that stays:
        // known once the round has run.
        let bytes: usize = lowered.iter().map(Vec::capacity).sum::<usize>() * size_of::<usize>();
        if bytes > lists {
            r.mem.grow(bytes - lists)?;
            lists = bytes;
        }
        for w in lowered.into_iter().flatten() {
            degree[w] -= 1;
        }
        r.mem.check_now()?;
    }
    Ok((core, rounds))
}

fn kcore<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let (core, rounds) = core_values(p, r)?;
    #[cfg(test)]
    if let Some(k) = &r.sched.probe {
        super::sched::probe::record_rounds(k, "kcore", rounds);
    }
    let _ = rounds;
    let mut rows = OutRows::new();
    for (v, c) in core.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c as i64)])?;
    }
    let degeneracy = core.iter().copied().max().unwrap_or(0);
    Ok(Output::Rows {
        rows,
        extra: vec![("degeneracy", Value::Int(degeneracy as i64))],
    })
}

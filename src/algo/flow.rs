//! The flows of the spanning trees, flows and cuts family (rmp #68):
//! ALG-155 maximum flow (parallel) and ALG-157 minimum-cost flow (one
//! worker). Both run from every node of `sourceNodes` to every node of
//! `targetNodes` over the edges in the run's orientation, each edge's
//! capacity its `capacityProperty` (0 without the key, so the flow is 0,
//! as GDS 2026.09.0 gives, measured). A capacity that is missing, not a
//! number, infinite or negative fails with 22N11, and so do a cost that is
//! missing, not a number or infinite, and an empty or common `sourceNodes`
//! and `targetNodes`; sums above the largest FLOAT64 fail with 22003 (rmp
//! #481). A super source feeds each source through an edge whose capacity is
//! the source's total outgoing capacity, and each target feeds a super
//! sink the same way, which the flow cannot exceed. Rows: one per edge
//! that carries flow, `(source, target, flow)`, parallel edges separately
//! (GDS's rows are per relationship, measured on flow30).
//!
//! * **155** (parallel) is a synchronous push-relabel written here (the
//!   reuse map names no permissive parallel source; GDS's parallel
//!   push-relabel is documented but not in its open repository).
//!   Goldberg and Tarjan's generic algorithm, as petgraph 0.8.3
//!   `maximum_flow/dinics.rs`, NetworKit @ `5f03e17cec09`
//!   `flow/Dinic.cpp` and pathfinding @ `cd4600b36ec0`
//!   `directed/edmonds_karp.rs` also guarantee the maximum value, runs in
//!   rounds of two phases, each by blocks of nodes reading the state the
//!   phase started from: in the push phase every active node (positive
//!   excess, neither super node) pushes along its admissible residual arcs
//!   (`h(u) = h(v) + 1`) in arc order; the two arcs of an edge are never
//!   both admissible, so no arc is pushed from both ends, and the pushes
//!   are applied in block order. In the relabel phase every active node
//!   without an admissible arc takes one more than the lowest height of
//!   its residual arcs' heads; heights only grow, so concurrent relabels
//!   keep the labelling valid. The rounds end when no node is active; the
//!   result is the same at every `concurrency`.
//!
//!   Heuristics (rmp #242; Cherkassky and Goldberg, "On implementing the
//!   push-relabel method for the maximum flow problem", Algorithmica 19,
//!   1997, where global relabelling decides the running time). Heights
//!   start as exact distance labels and are recomputed so after every
//!   round whose relabel work since the last recomputation exceeds Boost's
//!   threshold ([`global_relabel`], [`global_due`]): the distance to the
//!   sink in the residual graph, else the node count plus the distance to
//!   the source, else twice the node count. Exact labels are valid labels
//!   and at least the current ones, so the rounds above stay correct; a
//!   node that cannot reach the sink is lifted at once instead of rising
//!   one level per round (on the kgs dev prefix the earlier rounds did not
//!   finish in 600 s, rmp #242 FINDING). The gap heuristic is not applied:
//!   a gap's nodes cannot reach the sink, and the next global relabel
//!   lifts them. Each phase visits only the active nodes, kept ascending
//!   (TS-25 blocks of node indexes, each taking its active nodes), so a
//!   round costs the active nodes' arcs, not a scan of every node.
//! * **157** is a maximum flow of minimum cost found as NetworkX's
//!   `max_flow_min_cost` finds it (`algorithms/flow/mincost.py:352-356`
//!   @ `a4dde6c`, BSD-3-Clause): the maximum flow value F first, then a
//!   minimum-cost flow of F units from the super source to the super
//!   sink (rmp #234).
//!   1. Potentials: Bellman-Ford over the arcs with capacity, as
//!      NetworKit's `flow/SuccessiveShortestPath.cpp`
//!      `computeNodePotentials` (MIT, licence text below); a negative-cost
//!      cycle fails with 22N11.
//!   2. F: Dinic's algorithm (a breadth-first level graph, then a
//!      blocking flow by depth-first search with a current arc per node,
//!      until the sink is unreachable), as NetworKit @ `18eac5f`
//!      `flow/Dinic.cpp:56-143` and petgraph 0.8.3
//!      `algo/maximum_flow/dinics.rs:73-267` (MIT or Apache-2.0).
//!   3. The flow: network simplex with supply F at the super source and
//!      demand F at the super sink, ported from NetworkX's
//!      `network_simplex` (`algorithms/flow/networksimplex.py` @
//!      `a4dde6c`, BSD-3-Clause): its initial strongly feasible tree of
//!      artificial arcs to and from a root (`:548-577`, `:64-84`), its
//!      cycle, leaving-arc (the last of least residual capacity), flow
//!      and tree updates (parents, subtree sizes and a depth-first thread,
//!      `:86-325`, `:583-599`); with LEMON 1.3.1's block search pivot rule
//!      (`lemon/network_simplex.h:342-411`, Boost Software License 1.0,
//!      text below: blocks of max(√m, 10) arcs from where the last search
//!      stopped, the most negative reduced cost of the first block that
//!      has one) and LEMON's artificial cost for real costs,
//!      (largest cost + 1) · nodes (`:1096-1102`). A leaving arc is set
//!      exactly to the bound it reached (LEMON `changeFlow`, `:1320-1340`).
//!
//!   Both references assume integer data (NetworkX's docstring `:398-404`;
//!   LEMON `:67-69`); lpg's costs and capacities are real numbers, so a
//!   reduced cost within 16 units in the last place of the artificial
//!   cost of 0 counts as 0 (no pivot on rounding), and flow left on the
//!   artificial arcs up to 1e-9·F counts as rounding (beyond it: 50N00).
//!   Among flows of equal cost, the rows may differ from another
//!   algorithm's (user decision 2026-12-15, rmp #234). `alpha`, the
//!   scaling factor of GDS's cost-scaling algorithm, has no effect.
//!
//! NetworKit's licence (`License.txt`):
//!
//! > Copyright (c) 2013-2022 Henning Meyerhenke, NetworKit Contributors
//! > Copyright (c) 2013-2017 Karlsruhe Institute of Technology
//! > Copyright (c) 2017-2018 University of Cologne
//! > Copyright (c) 2018-2022 Humboldt-Universität zu Berlin
//! >
//! > MIT License (<http://opensource.org/licenses/MIT>)
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining
//! > a copy of this software and associated documentation files (the
//! > "Software"), to deal in the Software without restriction, including
//! > without limitation the rights to use, copy, modify, merge, publish,
//! > distribute, sublicense, and/or sell copies of the Software, and to
//! > permit persons to whom the Software is furnished to do so, subject to
//! > the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be
//! > included in all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! > NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS
//! > BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN
//! > ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
//! > CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! > SOFTWARE.
//!
//! LEMON's licence (`LICENSE`, the Boost Software License 1.0):
//!
//! > Copyright (C) 2003-2012 Egervary Jeno Kombinatorikus Optimalizalasi
//! > Kutatocsoport (Egervary Combinatorial Optimization Research Group,
//! > EGRES).
//! >
//! > Permission is hereby granted, free of charge, to any person or
//! > organization obtaining a copy of the software and accompanying
//! > documentation covered by this license (the "Software") to use,
//! > reproduce, display, distribute, execute, and transmit the Software,
//! > and to prepare derivative works of the Software, and to permit
//! > third-parties to whom the Software is furnished to do so, all subject
//! > to the following:
//! >
//! > The copyright notices in the Software and this entire statement,
//! > including the above license grant, this restriction and the
//! > following disclaimer, must be included in all copies of the
//! > Software, in whole or in part, and all derivative works of the
//! > Software, unless such copies or derivative works are solely in the
//! > form of machine-executable object code generated by a source
//! > language processor.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, TITLE AND
//! > NON-INFRINGEMENT. IN NO EVENT SHALL THE COPYRIGHT HOLDERS OR ANYONE
//! > DISTRIBUTING THE SOFTWARE BE LIABLE FOR ANY DAMAGES OR OTHER
//! > LIABILITY, WHETHER IN CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
//! > OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
//! > THE SOFTWARE.

use super::config::{Def, Key, REL_WRITE, Ty, WRITE_PROPERTY};
use super::kernels::{NONE, id_value, node_index};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, with_projection};
use super::sched::{Pace, Sched};
use super::{Entry, OutRows, Output, Run, WriteKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

const FLOW_KEYS: &[Key] = &[
    Key::new("sourceNodes", Ty::Nodes, Def::Required),
    Key::new("targetNodes", Ty::Nodes, Def::Required),
    Key::new("capacityProperty", Ty::Str, Def::Absent),
];
const FLOW_WRITE_KEYS: &[Key] = &[
    REL_WRITE[0],
    Key::new(WRITE_PROPERTY, Ty::Str, Def::Required),
];

/// ALG-155: `gds.maxFlow.stream`, `.write`.
pub(crate) const MAX_FLOW: Entry = Entry {
    algs: &[155],
    stream: "gds.maxFlow.stream",
    write: Some("gds.maxFlow.write"),
    keys: FLOW_KEYS,
    parallel: true,
    edge_props: &["capacityProperty"],
    stream_columns: &["source", "target", "flow"],
    write_columns: &[
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "relationshipsWritten",
        "totalFlow",
        "configuration",
    ],
    run: run_max_flow,
    write_keys: FLOW_WRITE_KEYS,
    write_kind: WriteKind::RelsProp {
        src: 0,
        dst: 1,
        value: 2,
    },
    ..Entry::BASE
};

/// ALG-157: `gds.maxFlow.minCost.stream`, `.write`.
pub(crate) const MIN_COST_FLOW: Entry = Entry {
    algs: &[157],
    stream: "gds.maxFlow.minCost.stream",
    write: Some("gds.maxFlow.minCost.write"),
    keys: &[
        FLOW_KEYS[0],
        FLOW_KEYS[1],
        FLOW_KEYS[2],
        Key::new("costProperty", Ty::Str, Def::Absent),
        Key::new(
            "alpha",
            Ty::Float {
                min: 1.0,
                max: f64::INFINITY,
                max_open: false,
            },
            Def::Float(6.0),
        ),
    ],
    edge_props: &["capacityProperty", "costProperty"],
    stream_columns: &["source", "target", "flow"],
    write_columns: &[
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "relationshipsWritten",
        "totalFlow",
        "totalCost",
        "configuration",
    ],
    run: run_min_cost_flow,
    write_keys: FLOW_WRITE_KEYS,
    write_kind: WriteKind::RelsProp {
        src: 0,
        dst: 1,
        value: 2,
    },
    ..Entry::BASE
};

/// The residual network of a run: nodes `0..n`, the super source `n`
/// and sink `n + 1`; arc `2e` runs along edge `e`, arc `2e + 1` against
/// it. Edges `0..m` are the projection's forward positions.
pub(crate) struct Network {
    pub(crate) nodes: usize,
    pub(crate) m: usize,
    pub(crate) head: Vec<usize>,
    pub(crate) res: Vec<f64>,
    pub(crate) cost: Vec<f64>,
    /// The arcs leaving each node: `arcs[row[v]..row[v + 1]]`.
    pub(crate) row: Vec<usize>,
    pub(crate) arcs: Vec<usize>,
}

impl Network {
    pub(crate) fn tail(&self, a: usize) -> usize {
        self.head[a ^ 1]
    }

    pub(crate) fn of(&self, v: usize) -> &[usize] {
        &self.arcs[self.row[v]..self.row[v + 1]]
    }

    /// The flow on edge `e`.
    pub(crate) fn flow(&self, e: usize) -> f64 {
        self.res[2 * e + 1]
    }
}

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

/// A sum of capacities or costs above the largest FLOAT64.
fn too_large(what: &str) -> Error {
    Error::new(
        codes::C22003,
        format!("numeric value out of range: the {what} are too large to add"),
    )
}

/// `x` as a capacity: a finite number of at least 0.
fn capacity(x: f64) -> Result<f64, Error> {
    if x.is_finite() && x >= 0.0 {
        Ok(x)
    } else {
        Err(invalid(
            "capacityProperty must be a finite number of at least 0 on every edge",
        ))
    }
}

/// The residual network of `p` (module documentation). Its arrays are
/// counted first and allocated at their lengths, reserved from `mem`
/// (rmp #174): two arcs per row entry of the projection in the run's
/// orientation and per distinct source and target, each with a head, a
/// residual capacity, a cost, a tail (while building) and a slot in
/// `arcs`; the row offsets and their copy; the capacities out of and into
/// each node; the sorted copies of the sources and targets.
///
/// # Errors
///
/// 22N11 and 22003 for capacities and costs (module documentation); as
/// [`Mem::grow`]; the status check's error.
fn network<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    sched: &Sched,
    sources: &[usize],
    targets: &[usize],
    cap: Option<usize>,
    cost: Option<usize>,
) -> Result<Network, Error> {
    let mut pace = Pace::new(sched);
    let n = p.node_count();
    let (s, t) = (n, n + 1);
    let entries: usize = (0..n).map(|v| p.out_degree(v)).sum();
    mem.grow((sources.len() + targets.len()) * size_of::<usize>() + 2 * n * size_of::<f64>())?;
    let mut sources = sources.to_vec();
    sources.sort_unstable();
    sources.dedup();
    let mut targets = targets.to_vec();
    targets.sort_unstable();
    targets.dedup();
    let arcs_len = 2 * (entries + sources.len() + targets.len());
    let nodes = n + 2;
    mem.grow(
        arcs_len * (3 * size_of::<usize>() + 2 * size_of::<f64>())
            + 2 * (nodes + 1) * size_of::<usize>(),
    )?;
    let mut head = Vec::with_capacity(arcs_len);
    let mut res = Vec::with_capacity(arcs_len);
    let mut costs = Vec::with_capacity(arcs_len);
    let mut out_cap = vec![0.0f64; n];
    let mut in_cap = vec![0.0f64; n];
    let mut tails = Vec::with_capacity(arcs_len);
    for (u, oc) in out_cap.iter_mut().enumerate() {
        pace.step(1)?;
        for (v, slot) in p.out(u) {
            pace.step(1)?;
            let v = v.index();
            let c = cap.map_or(Ok(0.0), |i| capacity(p.edge_prop(i, slot)))?;
            let c = if u == v { 0.0 } else { c };
            let k = cost.map_or(0.0, |i| p.edge_prop(i, slot));
            if !k.is_finite() {
                return Err(invalid(
                    "costProperty must be a finite number on every edge",
                ));
            }
            head.push(v);
            head.push(u);
            res.push(c);
            res.push(0.0);
            costs.push(k);
            costs.push(-k);
            tails.push(u);
            tails.push(v);
            *oc += c;
            in_cap[v] += c;
        }
    }
    let sum = |xs: &[usize], cap: &[f64]| xs.iter().map(|x| cap[*x]).sum::<f64>();
    if !(sum(&sources, &out_cap).is_finite() && sum(&targets, &in_cap).is_finite()) {
        return Err(too_large("capacities"));
    }
    let m = head.len() / 2;
    for x in &sources {
        head.extend([*x, s]);
        res.extend([out_cap[*x], 0.0]);
        costs.extend([0.0, 0.0]);
        tails.extend([s, *x]);
    }
    for x in &targets {
        head.extend([t, *x]);
        res.extend([in_cap[*x], 0.0]);
        costs.extend([0.0, 0.0]);
        tails.extend([*x, t]);
    }
    let mut row = vec![0usize; nodes + 1];
    for u in &tails {
        pace.step(1)?;
        row[u + 1] += 1;
    }
    for v in 0..nodes {
        row[v + 1] += row[v];
    }
    let mut fill = row.clone();
    let mut arcs = vec![0usize; tails.len()];
    for (a, u) in tails.iter().enumerate() {
        pace.step(1)?;
        arcs[fill[*u]] = a;
        fill[*u] += 1;
    }
    Ok(Network {
        nodes,
        m,
        head,
        res,
        cost: costs,
        row,
        arcs,
    })
}

/// The source and target node indexes of a run.
fn ends<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
) -> Result<(Vec<usize>, Vec<usize>), Error> {
    let (from, to) = (r.cfg.nodes("sourceNodes"), r.cfg.nodes("targetNodes"));
    // The identifiers and their indexes.
    r.mem
        .grow((from.len() + to.len()) * 2 * size_of::<usize>())?;
    let mut sources = Vec::with_capacity(from.len());
    for id in from {
        sources.push(node_index(p, &Value::Node(id), "sourceNodes")?);
    }
    let mut targets = Vec::with_capacity(to.len());
    for id in to {
        targets.push(node_index(p, &Value::Node(id), "targetNodes")?);
    }
    targets.sort_unstable();
    let common = sources.iter().any(|s| targets.binary_search(s).is_ok());
    if sources.is_empty() || targets.is_empty() || common {
        return Err(invalid(
            "sourceNodes and targetNodes must each hold a node, and none in common",
        ));
    }
    Ok((sources, targets))
}

/// The rows of a network's flows (module documentation): one per edge
/// with flow, in edge order.
fn flow_rows<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    net: &Network,
) -> Result<OutRows, Error> {
    let mut rows = OutRows::new();
    let mut pace = Pace::new(r.sched);
    for e in 0..net.m {
        pace.step(1)?;
        let f = net.flow(e);
        if f > 0.0 {
            let (u, v) = (net.head[2 * e + 1], net.head[2 * e]);
            r.emit(
                &mut rows,
                vec![id_value(p, u), id_value(p, v), Value::Float(f)],
            )?;
        }
    }
    Ok(rows)
}

fn run_max_flow(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => max_flow(p, r))
}

/// The work after which [`push_relabel`] relabels globally: Boost's
/// `global_update_frequency` × work > α·n + m, with α = 6, frequency 0.5
/// and a relabel's work 12 plus its arcs (`beta`), as in Boost.Graph
/// `push_relabel_max_flow.hpp` @ `080429d` lines 157, 384-394, 461-464,
/// 800-802 (Boost Software License 1.0, the licence quoted above).
fn global_due(work: usize, nodes: usize, arcs: usize) -> bool {
    work > 2 * (6 * nodes + arcs)
}

/// Exact distance labels of `net`'s residual graph (module
/// documentation): a breadth-first search from the sink over reverse
/// residual arcs, in arc order, as Boost.Graph's
/// `global_distance_update` (`push_relabel_max_flow.hpp` @ `080429d`
/// lines 245-298); then, for the nodes it does not reach, one from the
/// source, their label the node count plus the distance; a node neither
/// reaches is given twice the node count, a height no active node can
/// push to. The source and the sink keep their labels.
///
/// # Errors
///
/// The status check's error.
fn global_relabel(
    net: &Network,
    height: &mut [usize],
    queue: &mut Vec<usize>,
    pace: &mut Pace<&Sched>,
) -> Result<(), Error> {
    let total = net.nodes;
    let (s, t) = (total - 2, total - 1);
    const NOT: usize = usize::MAX;
    for (v, h) in height.iter_mut().enumerate() {
        if v != s && v != t {
            *h = NOT;
        }
    }
    for (root, base) in [(t, 0usize), (s, total)] {
        queue.clear();
        queue.push(root);
        let mut at = 0;
        while at < queue.len() {
            let u = queue[at];
            at += 1;
            pace.step(1 + net.of(u).len())?;
            let d = if u == root { base } else { height[u] } + 1;
            for a in net.of(u) {
                let v = net.head[*a];
                if height[v] == NOT && net.res[*a ^ 1] > 0.0 {
                    height[v] = d;
                    queue.push(v);
                }
            }
        }
    }
    for h in height.iter_mut() {
        if *h == NOT {
            *h = 2 * total;
        }
    }
    Ok(())
}

/// ALG-155's push-relabel (module documentation); returns the number of
/// rounds. `round` runs once per round with the bytes the round's pushes
/// hold: the caller's reservation and status check.
///
/// # Errors
///
/// Those of `round` and of `sched`'s status check.
pub(crate) fn push_relabel(
    net: &mut Network,
    sched: &Sched,
    round: &mut dyn FnMut(usize) -> Result<(), Error>,
) -> Result<usize, Error> {
    let total = net.nodes;
    let n = total - 2;
    let s = n;
    let mut height = vec![0usize; total];
    let mut excess = vec![0.0f64; total];
    height[s] = total;
    for i in net.row[s]..net.row[s + 1] {
        let a = net.arcs[i];
        let d = net.res[a];
        if d > 0.0 {
            net.res[a] -= d;
            net.res[a ^ 1] += d;
            excess[net.head[a]] += d;
            excess[s] -= d;
        }
    }
    trace!("init", "{:?}", &excess[..n]);
    let mut queue: Vec<usize> = Vec::with_capacity(total);
    let mut pace = Pace::new(sched);
    global_relabel(net, &mut height, &mut queue, &mut pace)?;
    trace!("global", "{:?}", &height[..n]);
    // PERF: the active nodes, ascending, instead of scans of every node
    // per phase (rmp #242).
    let mut active: Vec<usize> = Vec::with_capacity(n);
    active.extend((0..n).filter(|v| excess[*v] > 0.0));
    let mut next: Vec<usize> = Vec::with_capacity(n);
    let mut listed = vec![false; total];
    let mut work = 0usize;
    let mut rounds = 0;
    while !active.is_empty() {
        rounds += 1;
        // Push phase: each block of nodes takes its active nodes (TS-25
        // Parallelism: blocks depend on n only).
        let (net_ref, h, ex, act) = (&*net, &height, &excess, &active);
        let pushes = sched.map(|_, range| {
            let mut out: Vec<(usize, f64)> = Vec::new();
            let lo = act.partition_point(|v| *v < range.start);
            let hi = act.partition_point(|v| *v < range.end);
            for &u in &act[lo..hi] {
                let mut left = ex[u];
                for a in net_ref.of(u) {
                    let a = *a;
                    if net_ref.res[a] > 0.0 && h[u] == h[net_ref.head[a]] + 1 {
                        let d = left.min(net_ref.res[a]);
                        out.push((a, d));
                        left -= d;
                        if left == 0.0 {
                            break;
                        }
                    }
                }
            }
            out
        })?;
        trace!(
            "push",
            "{rounds} {:?}",
            pushes
                .iter()
                .flatten()
                .map(|(a, d)| (net.tail(*a), net.head[*a], *a, *d))
                .collect::<Vec<_>>()
        );
        round(pushes.iter().map(Vec::capacity).sum::<usize>() * size_of::<(usize, f64)>())?;
        for v in &active {
            listed[*v] = true;
        }
        next.clear();
        for (a, d) in pushes.into_iter().flatten() {
            net.res[a] -= d;
            net.res[a ^ 1] += d;
            excess[net.tail(a)] -= d;
            let v = net.head[a];
            excess[v] += d;
            if v < n && !listed[v] {
                listed[v] = true;
                next.push(v);
            }
        }
        next.extend(active.iter().copied());
        for v in &next {
            listed[*v] = false;
        }
        next.retain(|v| excess[*v] > 0.0);
        next.sort_unstable();
        std::mem::swap(&mut active, &mut next);
        // Relabel phase over the nodes active after the pushes.
        let (net_ref, h, act) = (&*net, &height, &active);
        let relabels = sched.map(|_, range| {
            let mut work = 0usize;
            let lo = act.partition_point(|v| *v < range.start);
            let hi = act.partition_point(|v| *v < range.end);
            let mut out: Vec<(usize, usize)> = Vec::with_capacity(hi - lo);
            for &u in &act[lo..hi] {
                let arcs = net_ref.of(u);
                if arcs
                    .iter()
                    .any(|a| net_ref.res[*a] > 0.0 && h[u] == h[net_ref.head[*a]] + 1)
                {
                    continue;
                }
                work += 12 + arcs.len();
                if let Some(low) = arcs
                    .iter()
                    .filter(|a| net_ref.res[**a] > 0.0)
                    .map(|a| h[net_ref.head[*a]])
                    .min()
                {
                    out.push((u, low + 1));
                }
            }
            (out, work)
        })?;
        for (out, w) in relabels {
            work += w;
            for (u, x) in out {
                height[u] = x;
            }
        }
        trace!("height", "{rounds} {:?} {:?}", &height[..n], &excess[..n]);
        if global_due(work, total, net.head.len()) {
            global_relabel(net, &mut height, &mut queue, &mut pace)?;
            trace!("global", "{:?}", &height[..n]);
            work = 0;
        }
    }
    Ok(rounds)
}

fn max_flow<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let (sources, targets) = ends(p, r)?;
    let n = p.node_count();
    // Heights, excesses, the search queue, the active list, that of the next
    // round, the flags, and the new heights of a round.
    r.mem
        .grow((n + 2) * (6 * size_of::<usize>() + size_of::<f64>() + 1))?;
    let cap = r.cfg.has("capacityProperty").then_some(0);
    let mut net = network(p, r.mem, r.sched, &sources, &targets, cap, None)?;
    let mut held = 0;
    push_relabel(&mut net, r.sched, &mut |bytes| {
        if bytes > held {
            r.mem.grow(bytes - held)?;
            held = bytes;
        }
        r.mem.check_now()
    })?;
    let rows = flow_rows(p, r, &net)?;
    // The flow into the sink is the flow out of the targets.
    let into_sink: f64 = net
        .arcs
        .iter()
        .filter(|a| **a % 2 == 0 && net.head[**a] == n + 1)
        .map(|a| net.res[a ^ 1])
        .sum();
    Ok(Output::Rows {
        rows,
        extra: vec![("totalFlow", Value::Float(into_sink))],
    })
}

fn run_min_cost_flow(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => min_cost_flow(p, r))
}

/// Bellman-Ford potentials over the arcs with capacity (module
/// documentation, ALG-157 step 1).
///
/// # Errors
///
/// 22N11 for a negative-cost cycle; the status check's error.
fn potentials(net: &Network, r: &mut Run<'_, '_>) -> Result<Vec<f64>, Error> {
    let total = net.nodes;
    let mut pot = vec![0.0f64; total];
    let mut pace = Pace::new(r.sched);
    for i in 0..=total {
        let mut updated = false;
        for a in 0..net.head.len() {
            pace.step(1)?;
            if net.res[a] <= 0.0 {
                continue;
            }
            let (u, v) = (net.tail(a), net.head[a]);
            if pot[u] + net.cost[a] < pot[v] {
                pot[v] = pot[u] + net.cost[a];
                updated = true;
            }
        }
        if !updated {
            break;
        }
        // One check per pass over the arcs (rmp #223): the passes are
        // O(V·E) together.
        r.mem.check_now()?;
        trace!("potential", "{i} {pot:?}");
        if i == total {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: the projection holds a negative-cost cycle",
            ));
        }
    }
    Ok(pot)
}

/// The value of a maximum flow from the super source to the super sink
/// of `net` by Dinic's algorithm (module documentation, ALG-157 step 2),
/// on a copy of the residual capacities: `net` is left as it is.
///
/// # Errors
///
/// As [`Mem::grow`]; the status check's error.
fn max_flow_value(net: &Network, mem: &mut Mem<'_>, sched: &Sched) -> Result<f64, Error> {
    let mut pace = Pace::new(sched);
    let total = net.nodes;
    let (s, t) = (total - 2, total - 1);
    mem.grow(net.res.len() * size_of::<f64>() + 4 * total * size_of::<usize>())?;
    let mut res = net.res.clone();
    let mut level = vec![NONE; total];
    // The current arc of each node: a position in `net.arcs`.
    let mut next = vec![0usize; total];
    let mut queue: Vec<usize> = Vec::with_capacity(total);
    // The arcs of the path from `s` to `u`.
    let mut path: Vec<usize> = Vec::with_capacity(total);
    let mut value = 0.0;
    loop {
        mem.check_now()?;
        level.fill(NONE);
        level[s] = 0;
        queue.clear();
        queue.push(s);
        let mut h = 0;
        while h < queue.len() {
            let u = queue[h];
            h += 1;
            pace.step(1 + net.of(u).len())?;
            for a in net.of(u) {
                let v = net.head[*a];
                if res[*a] > 0.0 && level[v] == NONE {
                    level[v] = level[u] + 1;
                    queue.push(v);
                }
            }
        }
        if level[t] == NONE {
            return Ok(value);
        }
        next.copy_from_slice(&net.row[..total]);
        path.clear();
        let mut u = s;
        loop {
            if u == t {
                // The passes over the path.
                pace.step(1 + 3 * path.len())?;
                let b = path.iter().map(|a| res[*a]).fold(f64::INFINITY, f64::min);
                for a in &path {
                    res[*a] -= b;
                    res[*a ^ 1] += b;
                }
                value += b;
                // Back to the tail of the first arc the push saturated.
                let k = path.iter().position(|a| res[*a] <= 0.0).unwrap_or(0);
                u = if k < path.len() { net.tail(path[k]) } else { s };
                path.truncate(k);
                continue;
            }
            let mut advanced = false;
            while next[u] < net.row[u + 1] {
                pace.step(1)?;
                let a = net.arcs[next[u]];
                let v = net.head[a];
                if res[a] > 0.0 && level[v] == level[u] + 1 {
                    path.push(a);
                    u = v;
                    advanced = true;
                    break;
                }
                next[u] += 1;
            }
            if !advanced {
                // A dead end: retreat and pass over the arc into it.
                pace.step(1)?;
                match path.pop() {
                    None => break,
                    Some(a) => {
                        u = net.tail(a);
                        next[u] += 1;
                    }
                }
            }
        }
    }
}

/// No arc of the spanning tree ([`Simplex`]).
const NO_ARC: usize = usize::MAX;

/// The state of an arc of [`Simplex`]: in the spanning tree, or out of it
/// at its lower bound (no flow) or at its upper bound (full).
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Tree,
    Lower,
    Upper,
}

/// NetworkX's network simplex (`algorithms/flow/networksimplex.py`
/// @ `a4dde6c`, BSD-3-Clause; module documentation, ALG-157 step 3) on
/// the arcs of a [`Network`]: arc `k < m` is the network's edge pair
/// `(2k, 2k + 1)`, from `head[2k + 1]` to `head[2k]`, of capacity
/// `res[2k]` and cost `cost[2k]`; arc `m + u` is node `u`'s artificial
/// arc to or from the root `root`. The spanning tree is kept as NetworkX
/// keeps it: parents, parent arcs, subtree sizes and a depth-first
/// thread with each node's last descendant.
struct Simplex<'a> {
    net: &'a Network,
    m: usize,
    root: usize,
    /// Whether node `u`'s artificial arc runs from `u` to the root.
    up: Vec<bool>,
    art: f64,
    flow: Vec<f64>,
    state: Vec<State>,
    pot: Vec<f64>,
    parent: Vec<usize>,
    parent_arc: Vec<usize>,
    size: Vec<usize>,
    next: Vec<usize>,
    prev: Vec<usize>,
    last: Vec<usize>,
    /// The cycle of the current pivot: its nodes and arcs (`find_cycle`).
    wn: Vec<usize>,
    we: Vec<usize>,
}

impl Simplex<'_> {
    fn src(&self, k: usize) -> usize {
        if k < self.m {
            self.net.head[2 * k + 1]
        } else if self.up[k - self.m] {
            k - self.m
        } else {
            self.root
        }
    }

    fn dst(&self, k: usize) -> usize {
        if k < self.m {
            self.net.head[2 * k]
        } else if self.up[k - self.m] {
            self.root
        } else {
            k - self.m
        }
    }

    fn cap(&self, k: usize) -> f64 {
        if k < self.m {
            self.net.res[2 * k]
        } else {
            f64::INFINITY
        }
    }

    fn cost(&self, k: usize) -> f64 {
        if k < self.m {
            self.net.cost[2 * k]
        } else {
            self.art
        }
    }

    /// NetworkX `reduced_cost` (`:257-264`), signed by the arc's state as
    /// LEMON's block search signs it (`network_simplex.h:381`): negative
    /// when the arc may enter.
    fn reduced(&self, k: usize) -> f64 {
        let c = self.cost(k) - self.pot[self.src(k)] + self.pot[self.dst(k)];
        match self.state[k] {
            State::Lower => c,
            State::Upper => -c,
            State::Tree => 0.0,
        }
    }

    /// NetworkX `find_apex` (`:86-106`).
    fn apex(&self, mut p: usize, mut q: usize) -> usize {
        loop {
            while self.size[p] < self.size[q] {
                p = self.parent[p];
            }
            while self.size[p] > self.size[q] {
                q = self.parent[q];
            }
            if self.size[p] == self.size[q] {
                if p == q {
                    return p;
                }
                p = self.parent[p];
                q = self.parent[q];
            }
        }
    }

    /// NetworkX `find_cycle` (`:120-137`): the nodes and arcs of the cycle
    /// that arc `i` from `p` to `q` closes, from the apex through `p`, `q`
    /// and back, into `wn` and `we`.
    fn find_cycle(&mut self, i: usize, p: usize, q: usize) {
        let w = self.apex(p, q);
        self.wn.clear();
        self.we.clear();
        let mut x = p;
        self.wn.push(x);
        while x != w {
            self.we.push(self.parent_arc[x]);
            x = self.parent[x];
            self.wn.push(x);
        }
        self.wn.reverse();
        self.we.reverse();
        self.we.push(i);
        let mut x = q;
        while x != w {
            self.wn.push(x);
            self.we.push(self.parent_arc[x]);
            x = self.parent[x];
        }
    }

    /// NetworkX `residual_capacity` (`:308-316`): of arc `k` away from its
    /// end `p`.
    fn residual(&self, k: usize, p: usize) -> f64 {
        if self.src(k) == p {
            self.cap(k) - self.flow[k]
        } else {
            self.flow[k]
        }
    }

    /// NetworkX `remove_edge` (`:159-181`). Returns the nodes on the way
    /// from `s` to the root.
    fn remove_edge(&mut self, s: usize, t: usize) -> usize {
        let size_t = self.size[t];
        let prev_t = self.prev[t];
        let last_t = self.last[t];
        let next_last_t = self.next[last_t];
        self.parent[t] = NONE;
        self.parent_arc[t] = NO_ARC;
        self.next[prev_t] = next_last_t;
        self.prev[next_last_t] = prev_t;
        self.next[last_t] = t;
        self.prev[t] = last_t;
        let mut s = s;
        let mut steps = 0;
        while s != NONE {
            steps += 1;
            self.size[s] -= size_t;
            if self.last[s] == last_t {
                self.last[s] = prev_t;
            }
            s = self.parent[s];
        }
        steps
    }

    /// NetworkX `make_root` (`:183-219`).
    fn make_root(&mut self, q: usize, path: &mut Vec<usize>) {
        path.clear();
        let mut x = q;
        while x != NONE {
            path.push(x);
            x = self.parent[x];
        }
        path.reverse();
        for k in 1..path.len() {
            let (p, q) = (path[k - 1], path[k]);
            let size_p = self.size[p];
            let mut last_p = self.last[p];
            let prev_q = self.prev[q];
            let last_q = self.last[q];
            let next_last_q = self.next[last_q];
            self.parent[p] = q;
            self.parent[q] = NONE;
            self.parent_arc[p] = self.parent_arc[q];
            self.parent_arc[q] = NO_ARC;
            self.size[p] = size_p - self.size[q];
            self.size[q] = size_p;
            self.next[prev_q] = next_last_q;
            self.prev[next_last_q] = prev_q;
            self.next[last_q] = q;
            self.prev[q] = last_q;
            if last_p == last_q {
                self.last[p] = prev_q;
                last_p = prev_q;
            }
            self.prev[p] = last_q;
            self.next[last_q] = p;
            self.next[last_p] = q;
            self.prev[q] = last_p;
            self.last[q] = last_p;
        }
    }

    /// NetworkX `add_edge` (`:221-243`). Returns the nodes on the way from
    /// `p` to the root.
    fn add_edge(&mut self, i: usize, p: usize, q: usize) -> usize {
        let last_p = self.last[p];
        let next_last_p = self.next[last_p];
        let size_q = self.size[q];
        let last_q = self.last[q];
        self.parent[q] = p;
        self.parent_arc[q] = i;
        self.next[last_p] = q;
        self.prev[q] = last_p;
        self.prev[next_last_p] = last_q;
        self.next[last_q] = next_last_p;
        let mut p = p;
        let mut steps = 0;
        while p != NONE {
            steps += 1;
            self.size[p] += size_q;
            if self.last[p] == last_p {
                self.last[p] = last_q;
            }
            p = self.parent[p];
        }
        steps
    }

    /// NetworkX `update_potentials` (`:245-255`).
    fn update_potentials(&mut self, i: usize, p: usize, q: usize) {
        let d = if q == self.dst(i) {
            self.pot[p] - self.cost(i) - self.pot[q]
        } else {
            self.pot[p] + self.cost(i) - self.pot[q]
        };
        let end = self.last[q];
        let mut x = q;
        loop {
            self.pot[x] += d;
            if x == end {
                break;
            }
            x = self.next[x];
        }
    }
}

/// ALG-157 step 3 (module documentation): the minimum-cost flow of
/// `value` units from the super source to the super sink of `net` by
/// network simplex; the flows are written back into `net.res`.
///
/// # Errors
///
/// 22003 if the costs are too large to add; as [`Mem::grow`]; the status
/// check's error; 50N00 if the artificial
/// arcs keep more than rounding (the value is a maximum flow, so a
/// feasible flow exists).
fn network_simplex(net: &mut Network, r: &mut Run<'_, '_>, value: f64) -> Result<(), Error> {
    let total = net.nodes;
    let (s, t) = (total - 2, total - 1);
    let m = net.head.len() / 2;
    let root = total;
    let ne = m + total;
    r.mem.grow(
        ne * (size_of::<f64>() + size_of::<State>())
            // The tree's six arrays, and the cycle's nodes and arcs and the
            // path of `make_root`, each three times while it grows.
            + (total + 1) * (15 * size_of::<usize>() + size_of::<f64>() + 1),
    )?;
    // LEMON's artificial cost for real costs (`network_simplex.h:1096-1102`),
    // from the largest cost magnitude: more than any path's cost.
    let mut big = 0.0f64;
    for k in 0..m {
        if net.res[2 * k] > 0.0 {
            big = big.max(net.cost[2 * k].abs());
        }
    }
    let art = (big + 1.0) * (total + 1) as f64;
    if !(art * total as f64).is_finite() {
        return Err(too_large("costs"));
    }
    // Reduced costs within this of 0 are 0 (module documentation): a few
    // units in the last place of the largest potential.
    let tol = 16.0 * f64::EPSILON * art;
    // NetworkX's initial strongly feasible tree (`:548-577`,
    // `initialize_spanning_tree` `:64-84`): node `u` hangs from the root by
    // its artificial arc, towards the root unless it has a demand.
    let mut up = vec![true; total];
    up[t] = false;
    let mut flow = vec![0.0f64; ne];
    flow[m + s] = value;
    flow[m + t] = value;
    let mut pot = vec![art; total + 1];
    pot[t] = -art;
    pot[root] = 0.0;
    let mut state = vec![State::Lower; ne];
    for st in &mut state[m..] {
        *st = State::Tree;
    }
    let mut parent = vec![root; total + 1];
    parent[root] = NONE;
    let mut parent_arc: Vec<usize> = (m..m + total).collect();
    parent_arc.push(NO_ARC);
    let mut size = vec![1usize; total + 1];
    size[root] = total + 1;
    let mut next: Vec<usize> = (1..=total).collect();
    next[total - 1] = root;
    next.push(0);
    let mut prev: Vec<usize> = vec![root];
    prev.extend(0..total);
    let mut last: Vec<usize> = (0..=total).collect();
    last[root] = total - 1;
    let mut x = Simplex {
        net: &*net,
        m,
        root,
        up,
        art,
        flow,
        state,
        pot,
        parent,
        parent_arc,
        size,
        next,
        prev,
        last,
        wn: Vec::new(),
        we: Vec::new(),
    };
    // LEMON's block search pivot rule (`network_simplex.h:342-411`): blocks
    // of max(√m, 10) arcs from where the last search stopped, the most
    // negative reduced cost of the first block that has one.
    let block = ((m as f64).sqrt() as usize).max(10);
    let mut next_arc = 0;
    let mut path = Vec::new();
    let mut pace = Pace::new(r.sched);
    loop {
        // Find the entering arc.
        let mut best = NO_ARC;
        let mut min = -tol;
        let mut cnt = block;
        let mut e = next_arc;
        let mut seen = 0;
        while seen < m {
            if x.state[e] != State::Tree && x.cap(e) > 0.0 {
                let c = x.reduced(e);
                if c < min {
                    min = c;
                    best = e;
                }
            }
            e += 1;
            if e == m {
                e = 0;
            }
            seen += 1;
            cnt -= 1;
            if cnt == 0 {
                // The block's status check (rmp #223).
                pace.step(block)?;
                if best != NO_ARC {
                    break;
                }
                cnt = block;
            }
        }
        next_arc = e;
        if best == NO_ARC {
            break;
        }
        let i = best;
        let (p, q) = if x.state[i] == State::Lower {
            (x.src(i), x.dst(i))
        } else {
            (x.dst(i), x.src(i))
        };
        x.find_cycle(i, p, q);
        // The passes over the cycle below.
        pace.step(4 * x.wn.len())?;
        // NetworkX `find_leaving_edge` (`:318-325`): the last arc of the
        // cycle of least residual capacity in the cycle's direction.
        let (mut j, mut sj, mut delta) = (NO_ARC, NONE, f64::INFINITY);
        for k in (0..x.we.len()).rev() {
            let d = x.residual(x.we[k], x.wn[k]);
            if d < delta {
                (j, sj, delta) = (x.we[k], x.wn[k], d);
            }
        }
        // NetworkX `augment_flow` (`:139-147`).
        if delta > 0.0 {
            for k in 0..x.we.len() {
                let (a, u) = (x.we[k], x.wn[k]);
                if x.src(a) == u {
                    x.flow[a] += delta;
                } else {
                    x.flow[a] -= delta;
                }
            }
        }
        // The leaving arc rests exactly at the bound it reached (LEMON
        // `changeFlow`, `network_simplex.h:1320-1340`).
        let at_upper = x.src(j) == sj;
        x.flow[j] = if at_upper { x.cap(j) } else { 0.0 };
        let leaving = if at_upper { State::Upper } else { State::Lower };
        if i == j {
            x.state[i] = leaving;
            continue;
        }
        x.state[i] = State::Tree;
        x.state[j] = leaving;
        // NetworkX's tree update (`:589-599`).
        let tj = if x.src(j) == sj { x.dst(j) } else { x.src(j) };
        let (mut ps, mut pt) = (sj, tj);
        if x.parent[pt] != ps {
            std::mem::swap(&mut ps, &mut pt);
        }
        let pos_i = x.we.iter().position(|a| *a == i).unwrap_or(0);
        let pos_j = x.we.iter().position(|a| *a == j).unwrap_or(0);
        let (p, q) = if pos_i > pos_j { (q, p) } else { (p, q) };
        let mut work = x.remove_edge(ps, pt);
        x.make_root(q, &mut path);
        work += path.len() + x.add_edge(i, p, q);
        // `q`'s subtree.
        work += x.size[q];
        x.update_potentials(i, p, q);
        pace.step(work)?;
    }
    // NetworkX's infeasibility test (`:604-605`), with rounding allowed.
    let rest: f64 = (m..ne).map(|k| x.flow[k].abs()).sum();
    if rest > 1e-9 * value.max(1.0) {
        return Err(Error::new(
            codes::C50N00,
            "internal error: the minimum-cost flow left flow on its artificial arcs",
        ));
    }
    let flow = std::mem::take(&mut x.flow);
    drop(x);
    for k in 0..m {
        let c = net.res[2 * k];
        if c > 0.0 {
            let f = flow[k].clamp(0.0, c);
            net.res[2 * k] = c - f;
            net.res[2 * k + 1] = f;
        }
    }
    Ok(())
}

/// ALG-157 (module documentation): a maximum flow of minimum cost on
/// `net`.
///
/// # Errors
///
/// 22N11 for a negative-cost cycle; as [`Mem::grow`]; the status check's
/// error.
pub(crate) fn min_cost_max_flow(net: &mut Network, r: &mut Run<'_, '_>) -> Result<(), Error> {
    let pot = potentials(net, r)?;
    let value = max_flow_value(net, r.mem, r.sched)?;
    trace!("value", "{value:?}");
    // The Bellman-Ford pass is kept for its 22N11 test (module
    // documentation); the simplex keeps potentials of its own.
    drop(pot);
    if value > 0.0 {
        network_simplex(net, r, value)?;
    }
    Ok(())
}

fn min_cost_flow<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let (sources, targets) = ends(p, r)?;
    let n = p.node_count();
    // The potentials, distances and excesses; the arcs reached by, the
    // touched and settled nodes, the excess and deficit lists; the flags.
    r.mem
        .grow((n + 2) * (5 * size_of::<usize>() + 3 * size_of::<f64>() + 1))?;
    let has_cap = r.cfg.has("capacityProperty");
    let cap = has_cap.then_some(0);
    let cost = r.cfg.has("costProperty").then_some(usize::from(has_cap));
    let mut net = network(p, r.mem, r.sched, &sources, &targets, cap, cost)?;
    min_cost_max_flow(&mut net, r)?;
    let rows = flow_rows(p, r, &net)?;
    let mut total_flow = 0.0;
    let mut total_cost = 0.0;
    let mut pace = Pace::new(r.sched);
    for e in 0..net.m {
        pace.step(1)?;
        let f = net.flow(e);
        if f > 0.0 {
            total_cost += f * net.cost[2 * e];
        }
    }
    for a in &net.arcs {
        if *a % 2 == 0 && net.head[*a] == n + 1 {
            total_flow += net.res[a ^ 1];
        }
    }
    trace!("total", "{total_flow:?} {total_cost:?}");
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("totalFlow", Value::Float(total_flow)),
            ("totalCost", Value::Float(total_cost)),
        ],
    })
}

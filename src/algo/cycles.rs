//! The cycles, tours and routing family (rmp #69): ALG-180 cycle
//! detection, ALG-181 simple-cycle enumeration, ALG-187 travelling
//! salesman, ALG-188 vehicle routing. All run on one worker
//! (`algorithm-entries.md` Parallel classification).
//!
//! * **180** ports MAGE @ `c72636014a8b`
//!   `cpp/cycles_module/algorithm/cycles.cpp` (`GetCycles`,
//!   `FindNonSpanningTreeEdges`, `FindFundamentalCycle`, `CombineCycles`;
//!   Apache-2.0, see `LICENSE-APACHE`; Memgraph Ltd., no copyright line in
//!   the file): on the undirected projection, the fundamental cycles of a
//!   depth-first spanning tree of each component, every combination of
//!   them whose symmetric difference is one cycle, then a two-node cycle
//!   per pair of nodes joined by parallel edges and per self-loop.
//!   Modified: an explicit stack instead of recursion; MAGE's mask is a
//!   32-bit integer, so more than 31 fundamental cycles in one component
//!   is undefined there, and lpg fails such a run with 22N11 above 63.
//! * **181** copies graphalgs @ `1f8a412ef4af` `src/elementary_circuits.rs`
//!   (`elementary_circuits`, `elementary_circuits_starting_at_s`; MIT,
//!   "Copyright (c) 2021 PrototypeRailGun", licence text in
//!   [`super::paths`]): for each node `s`, a search over nodes above `s`
//!   that records each path ending at a predecessor of `s`. Modified: over
//!   the projection instead of a petgraph `Graph`, parallel edges counted
//!   once, as graphalgs and NetworkX's `simple_cycles` count them. An
//!   undirected edge is a cycle of its two nodes, as a pair of opposite
//!   edges is ([`super::projection`], Undirected edges).
//! * **187** ports MAGE `python/mage/geography/travelling_salesman.py` and
//!   `distance_calculator.py` (`create_distance_matrix`, `solve_greedy`,
//!   `solve_2_approx`, `solve_1_5_approx`, `get_euler_circuit`,
//!   `get_hamiltonian_circuit`; Apache-2.0, as above): the haversine
//!   distance in metres between the `lat` and `lng` of the points, then a
//!   tour. Modified: MAGE's 1.5-approximation pairs the odd-degree
//!   vertices of the spanning tree in list order ("dummy perfect
//!   matchings", its own TODO), which voids the 1.5 bound the entry's
//!   verification row requires; lpg uses a minimum-weight perfect matching,
//!   as Christofides' algorithm and NetworkX's `christofides`
//!   (`approximation/traveling_salesman.py`, BSD-3-Clause, method only)
//!   do: Edmonds' blossom algorithm ([`super::blossom`], rmp #68), on the
//!   distances rounded to 2^-20 m, for any number of odd vertices (it
//!   replaces rmp #69's greedy fallback above 20, which voided the
//!   bound).
//! * **188** is the deterministic Clarke-Wright savings heuristic followed
//!   by 2-opt on each route (TS-25; user decision 2026-10-12, item D),
//!   over every node of the projection, with MAGE's parameters
//!   (`python/vrp.py`: `depot_node`, `number_of_vehicles` default 1,
//!   at least 1) and output columns. No capacity applies, as in MAGE.
//!   Savings `d(0,i) + d(0,j) − d(i,j)` are taken in decreasing order
//!   (ties by node pair); two routes merge when the pair joins an end of
//!   each; positive savings first, then, while more routes than vehicles
//!   remain, the best remaining ones.

use std::collections::{BTreeMap, BTreeSet};

use super::kernels::{self, id_value, node_index};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, with_projection};
use super::sched::{Pace, Sched};
use super::structure::sort_paced;
use super::traversal::{HighWater, list_row_bytes, path_value_bytes};
use super::{Arg, ArgDefault, Entry, OutRows, Output, Run};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

/// ALG-180: `cycles.get`.
pub(crate) const CYCLES: Entry = Entry {
    algs: &[180],
    stream: "cycles.get",
    undirected: true,
    stream_columns: &["cycle_id", "node"],
    run: run_cycles,
    ..Entry::BASE
};

/// ALG-181: `gds.elementaryCircuits.stream`.
pub(crate) const CIRCUITS: Entry = Entry {
    algs: &[181],
    stream: "gds.elementaryCircuits.stream",
    stream_columns: &["cycleId", "nodeIds", "path"],
    run: run_circuits,
    ..Entry::BASE
};

/// ALG-187: `tsp.solve`.
pub(crate) const TSP: Entry = Entry {
    algs: &[187],
    stream: "tsp.solve",
    stream_columns: &["sources", "destinations"],
    run: run_tsp,
    args: &[
        Arg::new("points", ArgDefault::Required),
        Arg::new("method", ArgDefault::Str("1.5_approx")),
    ],
    named_node_props: &["lat", "lng"],
    ..Entry::BASE
};

/// ALG-188: `vrp.route`.
pub(crate) const VRP: Entry = Entry {
    algs: &[188],
    stream: "vrp.route",
    stream_columns: &["from_vertex", "to_vertex"],
    run: run_vrp,
    args: &[
        Arg::new("depot_node", ArgDefault::Required),
        Arg::new("number_of_vehicles", ArgDefault::Null),
    ],
    named_node_props: &["lat", "lng"],
    ..Entry::BASE
};

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

fn run_cycles(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => cycles(p, r))
}

/// A frame of [`spanning_tree`]: the node, its neighbours (one per edge),
/// the next one, the neighbours already seen.
type Frame = (usize, Vec<usize>, usize, BTreeSet<usize>);

/// MAGE's `FindNonSpanningTreeEdges` from `root` over the undirected
/// projection, with an explicit stack, `frames`, empty before and after:
/// the parent and depth of each node of the component, and the edges that
/// are not tree edges, as sorted pairs. What a frame points to is reserved
/// by the caller.
///
/// # Errors
///
/// The status check's error; as [`Mem::grow`].
#[allow(clippy::too_many_arguments, reason = "the parts of one search")]
fn spanning_tree<I: Ix>(
    p: &DiskProjection<I>,
    root: usize,
    visited: &mut [bool],
    parent: &mut [usize],
    depth: &mut [usize],
    non_tree: &mut BTreeSet<(usize, usize)>,
    frames: &mut Vec<Frame>,
    mem: &mut Mem<'_>,
    pace: &mut Pace<&Sched>,
) -> Result<(), Error> {
    let targets = |v: usize| {
        let mut l = Vec::with_capacity(p.out_degree(v));
        l.extend(p.out(v).map(|(w, _)| w.index()));
        l
    };
    parent[root] = root;
    visited[root] = true;
    mem.push(frames, (root, targets(root), 0, BTreeSet::new()))?;
    while let Some((v, nbrs, at, unique)) = frames.last_mut() {
        // Each entry of `nbrs` was also read once to fill it.
        pace.step(2)?;
        let Some(&next) = nbrs.get(*at) else {
            frames.pop();
            continue;
        };
        *at += 1;
        let v = *v;
        if parent[v] != kernels::NONE && (next == parent[v] || unique.contains(&next)) {
            continue;
        }
        unique.insert(next);
        if visited[next] {
            trace!("nontree", "{v} {next}");
            non_tree.insert((v.min(next), v.max(next)));
            continue;
        }
        trace!("tree", "{v} {next}");
        parent[next] = v;
        depth[next] = depth[v] + 1;
        visited[next] = true;
        mem.push(frames, (next, targets(next), 0, BTreeSet::new()))?;
    }
    Ok(())
}

/// The length of the cycle [`fundamental`] returns: the nodes of the tree
/// path and the first one again.
fn cycle_len(a: usize, b: usize, depth: &[usize]) -> usize {
    depth[a].abs_diff(depth[b]) + 2
}

/// MAGE's `FindFundamentalCycle`: the tree path from the deeper end of a
/// non-tree edge up to the other, closed.
fn fundamental(a: usize, b: usize, parent: &[usize], depth: &[usize]) -> Option<Vec<usize>> {
    let (mut a, b) = if depth[a] < depth[b] { (b, a) } else { (a, b) };
    let mut cycle = Vec::with_capacity(cycle_len(a, b, depth));
    cycle.push(a);
    while depth[a] > depth[b] {
        a = parent[a];
        cycle.push(a);
    }
    if a != b {
        // MAGE throws: no cross edges in a depth-first tree.
        return None;
    }
    cycle.push(cycle[0]);
    Some(cycle)
}

/// MAGE's `CombineCycles`: the cycle that the symmetric difference of the
/// fundamental cycles of `mask` forms, if it is one cycle of more than two
/// nodes.
///
/// # Errors
///
/// The status check's error.
fn combine(
    mask: u64,
    fundamentals: &[Vec<usize>],
    pace: &mut Pace<&Sched>,
) -> Result<Option<Vec<usize>>, Error> {
    let mut count: BTreeMap<(usize, usize), u32> = BTreeMap::new();
    for (i, f) in fundamentals.iter().enumerate() {
        if mask & (1 << i) == 0 {
            continue;
        }
        for w in f.windows(2) {
            pace.step(1)?;
            *count.entry((w[0].min(w[1]), w[0].max(w[1]))).or_insert(0) += 1;
        }
    }
    let mut adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for ((a, b), c) in count {
        pace.step(1)?;
        if c % 2 == 0 {
            continue;
        }
        adj.entry(a).or_default().push(b);
        adj.entry(b).or_default().push(a);
    }
    if adj.values().any(|v| v.len() != 2) {
        return Ok(None);
    }
    let Some(&first) = adj.keys().next() else {
        return Ok(None);
    };
    let mut seen = BTreeSet::new();
    let mut cycle = Vec::new();
    let mut cur = first;
    while seen.insert(cur) {
        pace.step(1)?;
        cycle.push(cur);
        if let Some(next) = adj[&cur].iter().find(|x| !seen.contains(x)) {
            cur = *next;
        }
    }
    Ok((seen.len() == adj.len() && cycle.len() > 2).then_some(cycle))
}

fn cycles<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    // Class C (design Q5 §5.6): the non-tree edge set, then the pair map,
    // hold up to one entry per edge (a B-tree entry with its share of a
    // node: 64 bytes); a search's frames hold each edge at both ends in a
    // neighbour list (8 bytes) and in a set (up to 24). Per node, the three
    // arrays below (17 bytes) and the smallest allocation of a set (104).
    // Reserved before the search; the frames themselves as they are pushed.
    r.mem.grow(128 * n + p.edge_count() * 128)?;
    let mut frames: Vec<Frame> = Vec::new();
    let mut pace = Pace::new(r.sched);
    // The bytes reserved for the fundamental cycles of one component and
    // for combining them: the largest component's.
    let mut held = 0usize;
    let mut visited = vec![false; n];
    let mut parent = vec![kernels::NONE; n];
    let mut depth = vec![0usize; n];
    let mut found: Vec<Vec<usize>> = Vec::new();
    for root in 0..n {
        pace.step(1)?;
        if visited[root] {
            continue;
        }
        let mut non_tree = BTreeSet::new();
        spanning_tree(
            p,
            root,
            &mut visited,
            &mut parent,
            &mut depth,
            &mut non_tree,
            &mut frames,
            r.mem,
            &mut pace,
        )?;
        let mut fundamentals: Vec<Vec<usize>> = Vec::new();
        let mut nodes = 0usize;
        for (a, b) in &non_tree {
            pace.step(1)?;
            // Each cycle at its length; an entry of the count map and one
            // of the adjacency per distinct edge of a combination, at most
            // `n - 1` tree edges and 63 others.
            let len = cycle_len(*a, *b, &depth);
            let bytes = (nodes + len) * size_of::<usize>() + (nodes + len).min(n + 63) * 208;
            if bytes > held {
                r.mem.grow(bytes - held)?;
                held = bytes;
            }
            let Some(c) = fundamental(*a, *b, &parent, &depth) else {
                continue;
            };
            if fundamentals.len() == 63 {
                return Err(invalid(
                    "a component has more than 63 fundamental cycles, too many to combine",
                ));
            }
            pace.step(c.len())?;
            nodes += c.len();
            fundamentals.push(c);
        }
        trace!("fundamental", "{fundamentals:?}");
        for mask in 1..(1u64 << fundamentals.len()) {
            // Each of the bits of `mask` is tested.
            pace.step(1 + fundamentals.len() / 8)?;
            if let Some(c) = combine(mask, &fundamentals, &mut pace)? {
                trace!("cycle", "{mask} {c:?}");
                // The cycle's buffer and its vector header (rmp #95).
                r.mem.grow((c.capacity() + 3) * size_of::<usize>())?;
                r.mem.push(&mut found, c)?;
            }
        }
    }
    let mut rows = OutRows::new();
    for (id, c) in found.iter().enumerate() {
        for v in c {
            r.emit(
                &mut rows,
                vec![Value::Int(id as i64), Value::Node(p.id(*v))],
            )?;
        }
    }
    // Parallel edges and self-loops, each pair once.
    let mut id = found.len() as i64;
    let mut pairs: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for v in 0..n {
        for (w, _) in p.out(v) {
            pace.step(1)?;
            let w = w.index();
            if w >= v {
                *pairs.entry((v, w)).or_insert(0) += 1;
            }
        }
    }
    for ((a, b), c) in pairs {
        pace.step(1)?;
        // Under UNDIRECTED a pair is seen once per edge from its smaller
        // end, a self-loop twice.
        let edges = if a == b { c / 2 } else { c };
        if edges > 1 || a == b {
            trace!("cycle", "pair {a} {b}");
            for v in [a, b] {
                r.emit(&mut rows, vec![Value::Int(id), Value::Node(p.id(v))])?;
            }
            id += 1;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_circuits(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => circuits(p, r))
}

/// A task of graphalgs's search.
enum Task {
    Search(usize),
    Unblock(usize),
}

fn circuits<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    // The sorted successor lists on disk (design Q5 §5.4); `blocked`,
    // `is_pred` and the path in memory.
    let succ = super::derived::targets(p, r.mem)?;
    r.mem.grow(4 * n * size_of::<usize>())?;
    let mut rows = OutRows::new();
    let mut blocked = vec![false; n];
    // PERF (rmp #225): the predecessors of `s` from its incoming edges,
    // O(in-degree(s)) per start node, set and cleared in one vector;
    // graphalgs tests every node's successors for `s` (O(n + m) per start
    // node, 98.8 % of the samples on the `cycles.alg` synthetic graph).
    let mut is_pred = vec![false; n];
    let mut pace = Pace::new(r.sched);
    let mut path: Vec<usize> = Vec::with_capacity(n);
    // The row of the longest circuit so far.
    let mut held = HighWater::default();
    // Up to a task per edge of the nodes on the path.
    let mut tasks: Vec<Task> = Vec::new();
    for s in 0..n {
        pace.step(1)?;
        for (x, _) in p.inc(s) {
            pace.step(1)?;
            is_pred[x.index()] = true;
        }
        r.mem.push(&mut tasks, Task::Search(s))?;
        while let Some(task) = tasks.pop() {
            match task {
                Task::Search(v) => {
                    trace!("search", "{v}");
                    pace.step(1)?;
                    path.push(v);
                    blocked[v] = true;
                    r.mem.push(&mut tasks, Task::Unblock(v))?;
                    if is_pred[v] {
                        trace!("circuit", "{path:?}");
                        // The closed path, its edges and their costs; the
                        // list of its nodes; the path and the row's encoding.
                        let len = path.len() + 1;
                        let bytes = 3 * len * size_of::<usize>()
                            + list_row_bytes(len)
                            + path_value_bytes(len);
                        held.fit(r.mem, bytes)?;
                        let mut closed = Vec::with_capacity(len);
                        closed.extend_from_slice(&path);
                        closed.push(s);
                        // The path's edges are looked up in the rows of its
                        // nodes.
                        pace.step(path.iter().map(|x| 1 + p.out_degree(*x)).sum())?;
                        let (slots, _) = kernels::path_edges(p, false, &closed);
                        let ids: Vec<Value> = path.iter().map(|x| id_value(p, *x)).collect();
                        let row = vec![
                            Value::Int(rows.len() as i64),
                            Value::List(ids.into()),
                            kernels::path_value(p, &closed, &slots),
                        ];
                        r.emit(&mut rows, row)?;
                    }
                    for w in succ.of(v) {
                        pace.step(1)?;
                        if w > s && !blocked[w] {
                            r.mem.push(&mut tasks, Task::Search(w))?;
                        }
                    }
                }
                Task::Unblock(v) => {
                    trace!("unblock", "{v}");
                    blocked[v] = false;
                    path.pop();
                }
            }
        }
        for (x, _) in p.inc(s) {
            is_pred[x.index()] = false;
        }
    }
    p.check()?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// MAGE's distance in metres between two points (`distance_calculator.py`
/// `calculate_distance_between_points`, metric `m`).
pub(crate) fn metres(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    let r = 6371e3;
    let rad = std::f64::consts::PI / 180.00;
    let (phi1, phi2) = (lat1 * rad, lat2 * rad);
    let d_phi = (lat2 - lat1) * rad;
    let d_lambda = (lng2 - lng1) * rad;
    let a = (d_phi / 2.0).sin().powi(2) + phi1.cos() * phi2.cos() * (d_lambda / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    r * c
}

/// The distance matrix of the projected nodes `points`.
///
/// # Errors
///
/// 22N11 for a point without a position; the status check's error.
fn distances<I: Ix>(
    p: &DiskProjection<I>,
    points: &[usize],
    sched: &Sched,
) -> Result<Vec<Vec<f64>>, Error> {
    let mut pace = Pace::new(sched);
    let lat: Vec<f64> = points.iter().map(|v| p.node_prop(0, *v)).collect();
    let lng: Vec<f64> = points.iter().map(|v| p.node_prop(1, *v)).collect();
    p.check()?;
    if lat.iter().chain(&lng).any(|x| x.is_nan()) {
        return Err(invalid("every point needs a numeric lat and lng property"));
    }
    let k = points.len();
    let mut dm = vec![vec![0.0; k]; k];
    for i in 0..k {
        for j in i + 1..k {
            pace.step(1)?;
            let d = metres(lat[i], lng[i], lat[j], lng[j]);
            dm[i][j] = d;
            dm[j][i] = d;
        }
    }
    Ok(dm)
}

fn run_tsp(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => tsp(p, r))
}

fn tsp<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let points: Vec<usize> = match &r.args[0] {
        Value::List(l) => l
            .iter()
            .map(|v| match v {
                Value::Node(_) => node_index(p, v, "a point"),
                _ => Err(Error::new(
                    codes::C22G03,
                    "invalid value type: points must be a list of nodes",
                )),
            })
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(Error::new(
                codes::C22G03,
                "invalid value type: points must be a list of nodes",
            ));
        }
    };
    let method = match &r.args[1] {
        Value::String(s) => s.to_lowercase(),
        Value::Null => "1.5_approx".to_string(),
        _ => {
            return Err(Error::new(
                codes::C22G03,
                "invalid value type: method must be a string",
            ));
        }
    };
    let k = points.len();
    let pairs = k.saturating_mul(k);
    // Class C (design Q5 §5.6): the distance matrix (8 B per ordered pair)
    // and, for the spanning tree, the list of its edges (24 B per unordered
    // pair) and the second array of their sort.
    let tree = if method == "greedy" { 0 } else { 24 };
    r.mem
        .grow(pairs.saturating_mul(8 + tree).saturating_add(k * 256))?;
    let dm = distances(p, &points, r.sched)?;
    let go_on: &dyn Fn() -> bool = &|| r.sched.go_on();
    let order = match method.as_str() {
        "2_approx" => two_approx(&dm, go_on),
        "greedy" => greedy(&dm, go_on),
        _ if k <= 2 => christofides(&dm, go_on),
        _ => {
            let (tree_edges, odd) = odd_vertices(&dm, go_on);
            r.sched.status()?;
            // The matching runs after the tree's lists are freed: per
            // unordered pair of odd vertices the edge (32 B), its ends
            // (16 B), an entry in the list of each end (16 B), a flag, and
            // the copy of those lists that forming a blossom takes (16 B).
            let matching = odd.len().saturating_mul(odd.len()).saturating_mul(41);
            r.mem
                .grow(matching.saturating_sub(pairs.saturating_mul(tree)))?;
            tour(&dm, tree_edges, &odd, go_on)
        }
    };
    r.sched.status()?;
    let node = |i: usize| Value::Node(p.id(points[i]));
    let sources: Vec<Value> = order[..order.len().saturating_sub(1)]
        .iter()
        .map(|i| node(*i))
        .collect();
    let destinations: Vec<Value> = order.iter().skip(1).map(|i| node(*i)).collect();
    let mut rows = OutRows::new();
    r.emit(
        &mut rows,
        vec![
            Value::List(sources.into()),
            Value::List(destinations.into()),
        ],
    )?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// MAGE's `solve_greedy`: from point 0, the nearest unvisited point each
/// time, then back to 0. `go_on` as in [`two_opt`].
pub(crate) fn greedy(dm: &[Vec<f64>], go_on: &dyn Fn() -> bool) -> Vec<usize> {
    let mut pace = Pace::new(go_on);
    let k = dm.len();
    if k == 0 {
        return Vec::new();
    }
    let mut path = vec![0];
    let mut visited = vec![false; k];
    visited[0] = true;
    while path.len() != k {
        if !pace.go(k) {
            return path;
        }
        let last = path[path.len() - 1];
        let mut best: Option<(usize, f64)> = None;
        for (i, &d) in dm[last].iter().enumerate() {
            if last != i && !visited[i] && best.is_none_or(|(_, b)| b > d) {
                best = Some((i, d));
            }
        }
        let (i, _) = best.expect("an unvisited point");
        visited[i] = true;
        path.push(i);
    }
    path.push(0);
    path
}

/// A minimum spanning tree of the complete graph `dm` by Kruskal's
/// algorithm (NetworkX's `minimum_spanning_tree` default), edges in the
/// order they join the tree. `go_on` as in [`two_opt`].
fn mst(dm: &[Vec<f64>], go_on: &dyn Fn() -> bool) -> Vec<(usize, usize)> {
    let k = dm.len();
    let mut pace = Pace::new(go_on);
    let mut edges: Vec<(f64, usize, usize)> = Vec::with_capacity(k * k.saturating_sub(1) / 2);
    for (i, row) in dm.iter().enumerate() {
        if !pace.go(k - i) {
            return Vec::new();
        }
        for (j, d) in row.iter().enumerate().skip(i + 1) {
            edges.push((*d, i, j));
        }
    }
    if !sort_paced(&mut edges, &mut pace, |a, b| {
        a.0.total_cmp(&b.0).then((a.1, a.2).cmp(&(b.1, b.2)))
    }) {
        return Vec::new();
    }
    let mut root: Vec<usize> = (0..k).collect();
    fn find(root: &mut [usize], mut x: usize) -> usize {
        while root[x] != x {
            root[x] = root[root[x]];
            x = root[x];
        }
        x
    }
    let mut tree = Vec::new();
    for (_, i, j) in edges {
        if !pace.go(1) {
            break;
        }
        let (a, b) = (find(&mut root, i), find(&mut root, j));
        if a != b {
            root[a] = b;
            tree.push((i, j));
        }
    }
    tree
}

/// MAGE's `solve_2_approx`: the depth-first preorder of a minimum
/// spanning tree from point 0, closed. `go_on` as in [`two_opt`].
pub(crate) fn two_approx(dm: &[Vec<f64>], go_on: &dyn Fn() -> bool) -> Vec<usize> {
    let k = dm.len();
    if k <= 1 {
        return vec![0; k.min(1) * 2];
    }
    let mut adj = vec![Vec::new(); k];
    for (i, j) in mst(dm, go_on) {
        adj[i].push(j);
        adj[j].push(i);
    }
    let mut path = Vec::new();
    let mut seen = vec![false; k];
    let mut stack = vec![0];
    while let Some(v) = stack.pop() {
        if seen[v] {
            continue;
        }
        seen[v] = true;
        path.push(v);
        for w in adj[v].iter().rev() {
            if !seen[*w] {
                stack.push(*w);
            }
        }
    }
    path.push(path[0]);
    path
}

/// Christofides' tour (module documentation): a minimum spanning tree, a
/// minimum-weight perfect matching of its odd-degree vertices, an Euler
/// circuit of their union from the first tree edge's first end, shortcut.
/// `go_on` as in [`two_opt`].
pub(crate) fn christofides(dm: &[Vec<f64>], go_on: &dyn Fn() -> bool) -> Vec<usize> {
    let k = dm.len();
    if k <= 2 {
        let mut p: Vec<usize> = (0..k).collect();
        if k > 0 {
            p.push(0);
        }
        return p;
    }
    let (tree, odd) = odd_vertices(dm, go_on);
    tour(dm, tree, &odd, go_on)
}

/// The first half of [`christofides`]: the spanning tree of at least three
/// points and its vertices of odd degree.
fn odd_vertices(dm: &[Vec<f64>], go_on: &dyn Fn() -> bool) -> (Vec<(usize, usize)>, Vec<usize>) {
    let k = dm.len();
    let tree = mst(dm, go_on);
    let mut degree = vec![0usize; k];
    for (i, j) in &tree {
        degree[*i] += 1;
        degree[*j] += 1;
    }
    let odd: Vec<usize> = (0..k).filter(|v| degree[*v] % 2 == 1).collect();
    trace!("mst", "{tree:?}");
    trace!("odd", "{odd:?}");
    (tree, odd)
}

/// The second half of [`christofides`].
fn tour(
    dm: &[Vec<f64>],
    tree: Vec<(usize, usize)>,
    odd: &[usize],
    go_on: &dyn Fn() -> bool,
) -> Vec<usize> {
    let k = dm.len();
    if tree.len() + 1 != k {
        // The search for the tree was stopped.
        return Vec::new();
    }
    let mut edges = tree;
    edges.extend(min_matching(dm, odd, go_on));
    trace!("matching", "{:?}", &edges[k - 1..]);
    // Hierholzer's circuit over the multigraph `edges`.
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); k];
    for (e, (i, j)) in edges.iter().enumerate() {
        adj[*i].push((*j, e));
        adj[*j].push((*i, e));
    }
    let mut used = vec![false; edges.len()];
    let mut next = vec![0usize; k];
    let start = edges[0].0;
    let mut stack = vec![start];
    let mut circuit = Vec::new();
    while let Some(&v) = stack.last() {
        while next[v] < adj[v].len() && used[adj[v][next[v]].1] {
            next[v] += 1;
        }
        if next[v] == adj[v].len() {
            circuit.push(v);
            stack.pop();
        } else {
            let (w, e) = adj[v][next[v]];
            used[e] = true;
            stack.push(w);
        }
    }
    circuit.reverse();
    trace!("circuit", "{circuit:?}");
    // MAGE's `get_hamiltonian_circuit`: first visits, closed.
    let mut seen = vec![false; k];
    let mut path: Vec<usize> = circuit
        .into_iter()
        .filter(|v| !std::mem::replace(&mut seen[*v], true))
        .collect();
    path.push(path[0]);
    path
}

/// The scale of the integer weights of [`min_matching`]: distances in
/// units of 2^-20 m.
const MATCHING_SCALE: f64 = (1u64 << 20) as f64;

/// A minimum-weight perfect matching of `odd` (an even number of points;
/// module documentation): the maximum-cardinality maximum-weight matching
/// of [`super::blossom`] on the complete graph with weights `W − d`,
/// `d` each distance rounded to 2^-20 m and `W` the largest plus 1. A
/// perfect matching maximises the sum of `W − d` exactly when it
/// minimises the sum of `d`. `go_on` as in [`two_opt`].
pub(crate) fn min_matching(
    dm: &[Vec<f64>],
    odd: &[usize],
    go_on: &dyn Fn() -> bool,
) -> Vec<(usize, usize)> {
    let q = odd.len();
    let mut pace = Pace::new(go_on);
    let mut edges: Vec<(usize, usize, i128)> = Vec::with_capacity(q * q.saturating_sub(1) / 2);
    for a in 0..q {
        // The pairs of `a` are written here and read twice below.
        if !pace.go(3 * (q - a)) {
            return Vec::new();
        }
        for b in a + 1..q {
            let d = (dm[odd[a]][odd[b]] * MATCHING_SCALE).round() as i128;
            edges.push((a, b, d));
        }
    }
    let top = edges.iter().map(|e| e.2).max().unwrap_or(0) + 1;
    for e in &mut edges {
        e.2 = top - e.2;
    }
    let mate = super::blossom::max_weight_matching(q, &edges, true, go_on);
    (0..q)
        .filter_map(|a| mate[a].filter(|b| a < *b).map(|b| (odd[a], odd[b])))
        .collect()
}

fn run_vrp(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => vrp(p, r))
}

/// The length of a route that starts and ends at the depot (index 0).
#[cfg(test)]
pub(crate) fn route_length(dm: &[Vec<f64>], route: &[usize]) -> f64 {
    let mut prev = 0;
    let mut total = 0.0;
    for v in route.iter().chain(std::iter::once(&0)) {
        total += dm[prev][*v];
        prev = *v;
    }
    total
}

/// 2-opt on one route (customers between two depot visits): the first
/// improving reversal is applied until none improves.
///
/// `go_on` is asked by the work done ([`Pace`]) and ends the work early
/// with an unfinished result, which the caller then discards
/// ([`super::sched::Sched::go_on`], rmp #417).
pub(crate) fn two_opt(dm: &[Vec<f64>], route: &mut [usize], go_on: &dyn Fn() -> bool) {
    // Once per route: a run may have many short ones.
    if !go_on() {
        return;
    }
    let mut pace = Pace::new(go_on);
    let k = route.len();
    loop {
        let mut improved = false;
        for i in 0..k {
            for j in i + 1..k {
                if !pace.go(1) {
                    return;
                }
                let a = if i == 0 { 0 } else { route[i - 1] };
                let d = if j + 1 == k { 0 } else { route[j + 1] };
                let (b, c) = (route[i], route[j]);
                let delta = dm[a][c] + dm[b][d] - dm[a][b] - dm[c][d];
                if delta < -1e-9 {
                    route[i..=j].reverse();
                    if !pace.go((j - i) / 8) {
                        return;
                    }
                    trace!("move", "{i} {j} {route:?}");
                    improved = true;
                }
            }
        }
        if !improved {
            return;
        }
    }
}

/// Clarke-Wright savings then 2-opt (module documentation): routes of
/// indexes into `dm`, depot 0 left out. `go_on` as in [`two_opt`].
pub(crate) fn savings(
    dm: &[Vec<f64>],
    vehicles: usize,
    go_on: &dyn Fn() -> bool,
) -> Vec<Vec<usize>> {
    let k = dm.len();
    let mut pace = Pace::new(go_on);
    let mut routes: Vec<Option<Vec<usize>>> = (0..k).map(|i| (i > 0).then(|| vec![i])).collect();
    let mut of: Vec<usize> = (0..k).collect();
    let mut s: Vec<(f64, usize, usize)> = Vec::with_capacity(k * k.saturating_sub(1) / 2);
    for i in 1..k {
        if !pace.go(k - i) {
            return Vec::new();
        }
        for j in i + 1..k {
            s.push((dm[0][i] + dm[0][j] - dm[i][j], i, j));
        }
    }
    if !sort_paced(&mut s, &mut pace, |x, y| {
        y.0.total_cmp(&x.0).then((x.1, x.2).cmp(&(y.1, y.2)))
    }) {
        return Vec::new();
    }
    trace!(
        "savings",
        "{:?}",
        s.iter().map(|x| (x.1, x.2)).collect::<Vec<_>>()
    );
    let mut count = k.saturating_sub(1);
    for pass in 0..2 {
        for &(saving, i, j) in &s {
            if !pace.go(1) {
                return Vec::new();
            }
            if pass == 0 && saving <= 0.0 {
                break;
            }
            if pass == 1 && count <= vehicles {
                break;
            }
            let (ri, rj) = (of[i], of[j]);
            if ri == rj {
                continue;
            }
            let (a, b) = (
                routes[ri].as_ref().expect("a route"),
                routes[rj].as_ref().expect("a route"),
            );
            let i_end = a.first() == Some(&i) || a.last() == Some(&i);
            let j_end = b.first() == Some(&j) || b.last() == Some(&j);
            if !i_end || !j_end {
                continue;
            }
            let mut a = routes[ri].take().expect("a route");
            let mut b = routes[rj].take().expect("a route");
            // Join as … i, j …
            if a.last() != Some(&i) {
                a.reverse();
            }
            if b.first() != Some(&j) {
                b.reverse();
            }
            a.extend(b);
            // The joined route is reversed, copied and relabelled.
            if !pace.go(a.len()) {
                return Vec::new();
            }
            trace!("merge", "{pass} {i} {j} {a:?}");
            for v in &a {
                of[*v] = ri;
            }
            routes[ri] = Some(a);
            count -= 1;
        }
    }
    let mut out: Vec<Vec<usize>> = routes.into_iter().flatten().collect();
    for route in &mut out {
        two_opt(dm, route, go_on);
    }
    out
}

fn vrp<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let depot = node_index(p, &r.args[0], "depot_node")?;
    let vehicles = match &r.args[1] {
        Value::Null => 1,
        Value::Int(v) if *v >= 1 => usize::try_from(*v).unwrap_or(usize::MAX),
        Value::Int(_) => return Err(invalid("number_of_vehicles must be greater than 0")),
        _ => {
            return Err(Error::new(
                codes::C22G03,
                "invalid value type: number_of_vehicles must be an integer",
            ));
        }
    };
    let n = p.node_count();
    // Class C (design Q5 §5.6): the distance matrix (8 B per pair), the
    // savings list (24 B per unordered pair) and the scratch of its stable
    // sort (up to the list's length), measured by `algo::mem_check`
    // (rmp #95). Per node: the points and their positions (24 B), the
    // headers of the matrix's rows (24 B) and of the routes, twice (48 B),
    // a route's number (8 B), and the routes as they grow (up to 56 B).
    r.mem
        .grow(n.saturating_mul(n).saturating_mul(32) + n * 160)?;
    // Index 0 is the depot, then the other nodes in index order.
    let mut points = Vec::with_capacity(n);
    points.push(depot);
    points.extend((0..n).filter(|v| *v != depot));
    let dm = distances(p, &points, r.sched)?;
    let routes = savings(&dm, vehicles, &|| r.sched.go_on());
    r.sched.status()?;
    let mut rows = OutRows::new();
    for route in routes {
        let mut prev = 0;
        for v in route.iter().chain(std::iter::once(&0)) {
            r.emit(
                &mut rows,
                vec![
                    Value::Node(p.id(points[prev])),
                    Value::Node(p.id(points[*v])),
                ],
            )?;
            prev = *v;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

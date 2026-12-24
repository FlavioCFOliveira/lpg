//! Kernels shared by the traversal, path, cycle and structure families
//! (rmp #64, #69): node arguments, the GDS-order breadth-first and
//! depth-first traversals, Dijkstra with a predecessor tree, topological
//! levels, path rows and the edge between two nodes.
//!
//! * **Neighbour order.** GDS stores each adjacency list sorted by target
//!   (its compressed lists are delta-encoded), so its traversals visit
//!   neighbours in target order. lpg's projection holds a node's edges in
//!   adjacency-tree order, by edge type and then neighbour
//!   ([`super::projection`]), so the GDS-order kernels sort a node's
//!   distinct targets first ([`targets`]).
//! * **Breadth-first search** ([`bfs`], parallel). GDS's BFS is level
//!   synchronous: each level is expanded by its tasks in parallel, then
//!   merged so that the visit order is the sequential FIFO order: a new
//!   node takes the position of its earliest predecessor in the level,
//!   then its rank in that predecessor's sorted targets (GDS @
//!   `417d7ecf973d` `paths/traverse/BFS.java` `compute`, `BFSTask.java`
//!   `relaxNode`, `syncNextChunk`; GPL, studied only). Kùzu expands a
//!   frontier the same way, a morsel of nodes per task with a level
//!   barrier (Kùzu @ `89f0263cc7a1` `src/function/gds/gds_frontier.cpp`,
//!   `frontier_morsel.cpp`; MIT, studied). lpg expands each level by
//!   blocks of node indexes ([`super::sched`]): block *b* expands the
//!   level's nodes whose index falls in it and returns `(position, rank,
//!   target)` candidates; the merge keeps each target's first and sorts the
//!   targets by it, so the order is GDS's FIFO order at every
//!   `concurrency`. Rejected: Kùzu's dense frontier switch (a bitmap pass
//!   over every node per level), which only changes the cost.
//! * **Depth-first search** ([`dfs`], one worker): GDS's stack form,
//!   which marks a node visited when it is pushed and pushes a node's
//!   targets in target order (`DFS.java` `compute`, studied).
//! * **Dijkstra** ([`dijkstra`]): the binary-heap form with a predecessor
//!   per node, as below.
//! * **Topological levels** ([`levels`], parallel): Kahn's algorithm by
//!   levels. Level 0 holds the nodes without incoming edges; level *k* + 1
//!   the nodes whose last incoming edge comes from level *k*. Each round
//!   is computed by blocks (the targets of a block's level nodes) and
//!   merged in block order; the in-degree counts are integers, so the
//!   result does not depend on the order. A node's level is the length of
//!   the longest path that ends at it. GDS's topological sort and longest
//!   path also count down in-degrees from the sources
//!   (`dag/topologicalsort/TopologicalSort.java`,
//!   `dag/longestPath/DagLongestPath.java`, studied); they fork a task per
//!   ready node, which lpg replaces by rounds.
//!
//! **Origin of [`dijkstra`].** rustworkx-core @ `25398ab47f66`
//! (<https://github.com/Qiskit/rustworkx>, Apache-2.0, see
//! `LICENSE-APACHE`; the rustworkx contributors, the file carries no
//! copyright line), `rustworkx-core/src/shortest_path/dijkstra.rs`
//! (`dijkstra`, itself forked from petgraph): the heap of `MinScored`
//! entries, the visited map and the relaxation loop. Modified: a
//! predecessor node and edge per node instead of a cloned path per node,
//! dense arrays instead of a map, `f64` costs ordered by `total_cmp` with
//! the node index as tie-break, and a heap of bounded length
//! ([`SearchHeap`]).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use super::derived::Derived;
use super::mem::Mem;
use super::projection::{DiskProjection, Ix};
use super::sched::{Pace, Sched};
use super::traversal::HighWater;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

/// No node, no edge.
pub(crate) const NONE: usize = usize::MAX;

/// The dense index of the node `v` names (a node or an element
/// identifier), or 22N11 naming `what` if the projection does not hold it.
///
/// # Errors
///
/// As above; 22G03 if `v` is not a node or an integer.
pub(crate) fn node_index<I: Ix>(
    p: &DiskProjection<I>,
    v: &Value,
    what: &str,
) -> Result<usize, Error> {
    let id = match v {
        Value::Node(id) => *id,
        Value::Int(i) if *i >= 0 => i.cast_unsigned(),
        Value::Int(_) | Value::Null => {
            return Err(Error::new(
                codes::C22N11,
                format!("invalid argument: {what} is not a node"),
            ));
        }
        _ => {
            return Err(Error::new(
                codes::C22G03,
                format!("invalid value type: {what} must be a node"),
            ));
        }
    };
    p.dense(id).ok_or_else(|| {
        Error::new(
            codes::C22N11,
            format!("invalid argument: {what} is not in the projection"),
        )
    })
}

/// The cost of the edge at forward position `slot`: its first projected
/// edge property, or 1.0 when `weighted` is false.
pub(crate) fn cost<I: Ix>(p: &DiskProjection<I>, weighted: bool, slot: usize) -> f64 {
    if weighted { p.edge_prop(0, slot) } else { 1.0 }
}

/// The cheapest edge from `u` to `v` in the run's orientation (the first
/// of equal ones), with its cost.
pub(crate) fn best_slot<I: Ix>(
    p: &DiskProjection<I>,
    weighted: bool,
    u: usize,
    v: usize,
) -> Option<(usize, f64)> {
    let mut best: Option<(usize, f64)> = None;
    for (w, slot, c) in p.out_w(u, weighted) {
        if w.index() == v && best.is_none_or(|(_, b)| c < b) {
            best = Some((slot, c));
        }
    }
    best
}

/// The edges joining consecutive nodes of `nodes`, each the cheapest
/// ([`best_slot`]), and the cumulative costs from the first node.
pub(crate) fn path_edges<I: Ix>(
    p: &DiskProjection<I>,
    weighted: bool,
    nodes: &[usize],
) -> (Vec<usize>, Vec<f64>) {
    let mut slots = Vec::with_capacity(nodes.len().saturating_sub(1));
    let mut costs = Vec::with_capacity(nodes.len());
    let mut total = 0.0;
    costs.push(total);
    for w in nodes.windows(2) {
        let (slot, c) = best_slot(p, weighted, w[0], w[1]).unwrap_or((NONE, f64::NAN));
        slots.push(slot);
        total += c;
        costs.push(total);
    }
    (slots, costs)
}

/// A node as a GDS column holds it: its element identifier.
pub(crate) fn id_value<I: Ix>(p: &DiskProjection<I>, v: usize) -> Value {
    Value::Int(p.id(v).cast_signed())
}

/// The path value of `nodes` joined by the edges at `slots`; null if an
/// edge is missing.
pub(crate) fn path_value<I: Ix>(p: &DiskProjection<I>, nodes: &[usize], slots: &[usize]) -> Value {
    if nodes.is_empty() || slots.contains(&NONE) {
        return Value::Null;
    }
    let mut out = Vec::with_capacity(nodes.len() * 2 - 1);
    out.push(p.id(nodes[0]));
    for (slot, v) in slots.iter().zip(&nodes[1..]) {
        out.push(p.edge_id(*slot));
        out.push(p.id(*v));
    }
    Value::Path(out.into())
}

/// A PathRows row (`algorithm-entries.md`): `index`, `sourceNode`,
/// `targetNode`, `totalCost`, `nodeIds`, `costs`, `path`.
pub(crate) fn path_row<I: Ix>(
    p: &DiskProjection<I>,
    index: usize,
    nodes: &[usize],
    slots: &[usize],
    costs: &[f64],
) -> Vec<Value> {
    vec![
        Value::Int(index as i64),
        id_value(p, nodes[0]),
        id_value(p, nodes[nodes.len() - 1]),
        Value::Float(costs.last().copied().unwrap_or(0.0)),
        Value::List(
            nodes
                .iter()
                .map(|v| id_value(p, *v))
                .collect::<Vec<_>>()
                .into(),
        ),
        Value::List(
            costs
                .iter()
                .map(|c| Value::Float(*c))
                .collect::<Vec<_>>()
                .into(),
        ),
        path_value(p, nodes, slots),
    ]
}

/// A heap entry of a shortest-path search: the smallest score first, then
/// the smallest node index.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MinScored(pub(crate) f64, pub(crate) usize);

impl PartialEq for MinScored {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for MinScored {}

impl PartialOrd for MinScored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MinScored {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.total_cmp(&self.0).then(other.1.cmp(&self.1))
    }
}

/// The heap of a Dijkstra search over `n` nodes, whose memory does not
/// depend on the edges (rmp #416): it holds at most `2n` entries,
/// allocated once.
///
/// A search pushes a node again each time its distance decreases, up to
/// once per edge, and only the node's last entry counts. When the heap is
/// full, [`SearchHeap::push`] drops the entries that no longer count. At
/// most one per node remains, so at least `n` pushes lie between two of
/// these passes over `2n` entries, and a push stays O(log n) amortised.
/// The order of the entries that count is total, so they are popped in the
/// order of a heap that keeps every entry.
#[derive(Debug)]
pub(crate) struct SearchHeap {
    heap: BinaryHeap<MinScored>,
    limit: usize,
}

impl SearchHeap {
    /// The bytes of a heap over `n` nodes.
    pub(crate) const fn bytes(n: usize) -> usize {
        2 * n * size_of::<MinScored>()
    }

    /// An empty heap over `n` nodes.
    pub(crate) fn new(n: usize) -> SearchHeap {
        SearchHeap {
            heap: BinaryHeap::with_capacity(2 * n),
            limit: 2 * n,
        }
    }

    /// Adds `e`. `counts` tells whether an entry of the heap still counts:
    /// its node is not settled and its score is the node's distance. The
    /// distance of `e`'s node is already the score of `e`.
    pub(crate) fn push(&mut self, e: MinScored, counts: impl Fn(&MinScored) -> bool) {
        if self.heap.len() == self.limit {
            self.heap.retain(counts);
        }
        debug_assert!(self.heap.len() < self.limit, "one entry per node counts");
        self.heap.push(e);
    }

    /// Removes and returns the entry of the smallest score.
    pub(crate) fn pop(&mut self) -> Option<MinScored> {
        self.heap.pop()
    }
}

/// A shortest-path tree: each node's distance (infinite when not reached)
/// and its predecessor node and edge ([`NONE`] for the source and for
/// nodes not reached).
#[derive(Debug, Clone)]
pub(crate) struct Tree {
    pub(crate) dist: Vec<f64>,
    pub(crate) pred: Vec<usize>,
    pub(crate) slot: Vec<usize>,
}

impl Tree {
    /// A tree of `n` nodes where nothing is reached.
    pub(crate) fn new(n: usize) -> Tree {
        Tree {
            dist: vec![f64::INFINITY; n],
            pred: vec![NONE; n],
            slot: vec![NONE; n],
        }
    }

    /// The nodes and edges from the tree's root to `target`, if reached.
    pub(crate) fn walk(&self, target: usize) -> Option<(Vec<usize>, Vec<usize>)> {
        if self.dist[target].is_infinite() {
            return None;
        }
        self.trail(target)
    }

    /// [`Tree::walk`] to a `target` known to be reached, whose distance may
    /// be infinite.
    pub(crate) fn trail(&self, target: usize) -> Option<(Vec<usize>, Vec<usize>)> {
        let (mut nodes, mut slots) = (vec![target], Vec::new());
        let mut v = target;
        while self.pred[v] != NONE {
            slots.push(self.slot[v]);
            v = self.pred[v];
            nodes.push(v);
            if nodes.len() > self.dist.len() {
                // A predecessor cycle: no path (a negative cycle).
                return None;
            }
        }
        nodes.reverse();
        slots.reverse();
        Some((nodes, slots))
    }

    /// The distances along `nodes`.
    pub(crate) fn costs(&self, nodes: &[usize]) -> Vec<f64> {
        nodes.iter().map(|v| self.dist[*v]).collect()
    }
}

/// The bytes of a [`Tree`] and the visited flags of `n` nodes.
pub(crate) const fn tree_bytes(n: usize) -> usize {
    n * (8 + 8 + 8 + 1)
}

/// The bytes [`dijkstra`] holds for `n` nodes: the tree, the visited flags
/// and the heap.
pub(crate) const fn dijkstra_bytes(n: usize) -> usize {
    tree_bytes(n) + SearchHeap::bytes(n)
}

/// Dijkstra's algorithm from `source` over the run's orientation, with
/// costs [`cost`] (`weighted`; module documentation), read with the
/// adjacency ([`DiskProjection::out_w`]); stops once `stop` is settled.
/// Edges to a node already settled are skipped, as in the reference.
pub(crate) fn dijkstra<I: Ix>(
    p: &DiskProjection<I>,
    source: usize,
    weighted: bool,
    stop: Option<usize>,
) -> Tree {
    let n = p.node_count();
    let mut t = Tree::new(n);
    let mut visited = vec![false; n];
    let mut heap = SearchHeap::new(n);
    t.dist[source] = 0.0;
    heap.push(MinScored(0.0, source), |_| true);
    while let Some(MinScored(d, u)) = heap.pop() {
        if visited[u] {
            continue;
        }
        trace!("pop", "{u} {d:?}");
        if stop == Some(u) {
            break;
        }
        for (w, slot, c) in p.out_w(u, weighted) {
            let w = w.index();
            if visited[w] {
                continue;
            }
            let next = d + c;
            if next < t.dist[w] {
                trace!("relax", "{w} {next:?} {u} {}", p.edge_id(slot));
                t.dist[w] = next;
                t.pred[w] = u;
                t.slot[w] = slot;
                heap.push(MinScored(next, w), |e| !visited[e.1] && e.0 == t.dist[e.1]);
            }
        }
        visited[u] = true;
    }
    t
}

/// GDS's breadth-first order from `source` (module documentation): the
/// nodes in visit order, up to and including the first node of
/// `targets` that a processed level holds, over at most `max_depth`
/// levels (`None`: no limit).
///
/// # Errors
///
/// As [`Mem::grow`]; the scheduler's errors.
pub(crate) fn bfs<I: Ix>(
    p: &DiskProjection<I>,
    sched: &Sched,
    mem: &mut Mem<'_>,
    source: usize,
    max_depth: Option<u64>,
    targets_of: &[usize],
) -> Result<Vec<usize>, Error> {
    let n = p.node_count();
    // GDS's adjacency order: the distinct targets of each node, sorted.
    let t = super::derived::targets(p, mem)?;
    let mut visited = mem.vec(n, false)?;
    // Each node's first candidate: position and rank.
    let mut first = mem.vec(n, (NONE, NONE))?;
    // The order, and the level's (node, position) pairs by node.
    mem.grow(n * size_of::<usize>() + n * size_of::<(usize, usize)>())?;
    // The candidates of the largest level so far, each block's allocated at
    // the length of its nodes' targets.
    let mut held = HighWater::default();
    let mut order = Vec::with_capacity(n);
    visited[source] = true;
    order.push(source);
    let mut start = 0;
    let mut depth = 0u64;
    loop {
        if max_depth == Some(depth) {
            trace!("stop", "maxDepth {depth}");
            break;
        }
        let level = &order[start..];
        trace!("level", "{depth} {level:?}");
        if let Some(pos) = level.iter().position(|v| targets_of.contains(v)) {
            trace!("stop", "target {}", level[pos]);
            order.truncate(start + pos + 1);
            break;
        }
        let mut by_node: Vec<(usize, usize)> =
            level.iter().enumerate().map(|(pos, v)| (*v, pos)).collect();
        by_node.sort_unstable();
        let entries: usize = level.iter().map(|v| t.of(*v).len()).sum();
        held.fit(mem, entries * size_of::<(usize, usize, usize)>())?;
        let visited_ref = &visited;
        let parts = sched.map(|_, range| {
            let lo = by_node.partition_point(|(v, _)| *v < range.start);
            let hi = by_node.partition_point(|(v, _)| *v < range.end);
            let nodes = &by_node[lo..hi];
            let mut out = Vec::with_capacity(nodes.iter().map(|(v, _)| t.of(*v).len()).sum());
            for (v, pos) in nodes {
                for (rank, w) in t.of(*v).iter().enumerate() {
                    if !visited_ref[w] {
                        out.push((*pos, rank, w));
                    }
                }
                trace!("expand", "{v} at {pos}");
            }
            out
        })?;
        let next = order.len();
        for (pos, rank, w) in parts.into_iter().flatten() {
            if !visited[w] {
                visited[w] = true;
                order.push(w);
            }
            first[w] = first[w].min((pos, rank));
        }
        // No two targets share a candidate, so their order is unique.
        order[next..].sort_unstable_by_key(|w| first[*w]);
        trace!("append", "{:?}", &order[next..]);
        if order.len() == next {
            trace!("stop", "empty");
            break;
        }
        start = next;
        depth += 1;
    }
    Ok(order)
}

/// GDS's depth-first order from `source` (module documentation), up to
/// and including the first node of `targets_of` popped, expanding nodes
/// at depth below `max_depth` (`None`: no limit).
///
/// # Errors
///
/// As [`Mem::grow`].
pub(crate) fn dfs<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    source: usize,
    max_depth: Option<u64>,
    targets_of: &[usize],
) -> Result<Vec<usize>, Error> {
    let n = p.node_count();
    let t = super::derived::targets(p, mem)?;
    let mut visited = mem.vec(n, false)?;
    mem.grow(2 * n * size_of::<(usize, u64)>())?;
    let mut stack: Vec<(usize, u64)> = Vec::with_capacity(n);
    let mut order = Vec::with_capacity(n);
    visited[source] = true;
    stack.push((source, 0));
    while let Some((v, depth)) = stack.pop() {
        trace!("pop", "{v} {depth}");
        order.push(v);
        if targets_of.contains(&v) {
            trace!("stop", "target {v}");
            break;
        }
        if max_depth.is_none_or(|m| depth < m) {
            for w in t.of(v) {
                if !visited[w] {
                    trace!("push", "{w} {}", depth + 1);
                    visited[w] = true;
                    stack.push((w, depth + 1));
                }
            }
        }
    }
    Ok(order)
}

/// What an allocation takes beyond a few bytes asked for: the smallest
/// block of glibc's `malloc` is 32 bytes.
const ALLOCATION: usize = 32;

/// Kahn's topological levels over the run's orientation (module
/// documentation). Nodes on a cycle, or reachable from one, are in no
/// level.
///
/// # Errors
///
/// As [`Mem::grow`]; the scheduler's errors.
pub(crate) fn levels<I: Ix>(
    p: &DiskProjection<I>,
    sched: &Sched,
    mem: &mut Mem<'_>,
) -> Result<Vec<Vec<usize>>, Error> {
    let n = p.node_count();
    let mut indeg = mem.vec(n, 0usize)?;
    sched.fill(&mut indeg, |_, range, out| {
        for (d, v) in out.iter_mut().zip(range) {
            *d = p.inc(v).count();
        }
    })?;
    // The next level as it is found, and the levels, each allocated at its
    // length.
    mem.grow(2 * n * size_of::<usize>())?;
    let mut next = Vec::with_capacity(n);
    next.extend((0..n).filter(|v| indeg[*v] == 0));
    let mut out: Vec<Vec<usize>> = Vec::new();
    // The targets of the largest level so far, each block's allocated at
    // their number.
    let mut held = HighWater::default();
    let mut pace = Pace::new(sched);
    while !next.is_empty() {
        mem.grow(ALLOCATION)?;
        let level = next.clone();
        next.clear();
        trace!("level", "{} {level:?}", out.len());
        let targets = |nodes: &[usize]| nodes.iter().map(|v| p.out_degree(*v)).sum::<usize>();
        held.fit(mem, targets(&level) * size_of::<usize>())?;
        let parts = sched.map(|_, range| {
            let lo = level.partition_point(|v| *v < range.start);
            let hi = level.partition_point(|v| *v < range.end);
            let nodes = &level[lo..hi];
            let mut out = Vec::with_capacity(targets(nodes));
            for v in nodes {
                out.extend(p.out(*v).map(|(w, _)| w.index()));
            }
            out
        })?;
        for w in parts.into_iter().flatten() {
            pace.step(1)?;
            indeg[w] -= 1;
            if indeg[w] == 0 {
                next.push(w);
            }
        }
        next.sort_unstable();
        mem.push(&mut out, level)?;
    }
    Ok(out)
}

/// The simple graph of a projection (rmp #67, #68): the distinct other
/// ends of each node's edges in the run's orientation, sorted by index,
/// the node itself left out, on disk ([`super::derived::simple`]). Under
/// `UNDIRECTED` it is the simple undirected graph that triangle, clique,
/// matching and colouring entries read; parallel edges count once and
/// self-loops not at all.
pub(crate) type Simple = Derived;

/// The simple graph of `p` ([`Simple`]) in the run's orientation.
///
/// # Errors
///
/// As [`super::derived::simple`].
pub(crate) fn simple<I: Ix>(p: &DiskProjection<I>, mem: &mut Mem<'_>) -> Result<Simple, Error> {
    super::derived::simple(p, mem, false)
}

/// The simple undirected graph of `p` whatever the run's orientation:
/// both directions of every edge (K-1 colouring, rmp #68).
///
/// # Errors
///
/// As [`super::derived::simple`].
pub(crate) fn simple_undirected<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
) -> Result<Simple, Error> {
    super::derived::simple(p, mem, true)
}

/// An indexed binary min-heap over elements `0..n` with a cost each
/// (rmp #68): the textbook array heap rooted at position 1, with
/// decrease- and increase-key. Ties are left where the sift operations,
/// which move an element only past a strictly larger cost, leave them,
/// so equal costs come out in an order fixed by the operations' sequence.
#[derive(Debug, Clone)]
pub(crate) struct IndexedHeap {
    heap: Vec<usize>,
    at: Vec<usize>,
    cost: Vec<f64>,
}

impl IndexedHeap {
    /// An empty heap over `n` elements, allocated for all of them.
    pub(crate) fn new(n: usize) -> IndexedHeap {
        let mut heap = Vec::with_capacity(n + 1);
        heap.push(0);
        IndexedHeap {
            heap,
            at: vec![0; n],
            cost: vec![0.0; n],
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.heap.len() == 1
    }

    /// Whether `e` is in the heap.
    pub(crate) fn contains(&self, e: usize) -> bool {
        self.at[e] > 0
    }

    /// The last cost given to `e`.
    pub(crate) fn cost(&self, e: usize) -> f64 {
        self.cost[e]
    }

    fn less(&self, a: usize, b: usize) -> bool {
        self.cost[a] < self.cost[b]
    }

    fn place(&mut self, pos: usize, e: usize) {
        self.heap[pos] = e;
        self.at[e] = pos;
    }

    fn up(&mut self, from: usize) -> bool {
        let e = self.heap[from];
        let mut i = from;
        while i > 1 && self.less(e, self.heap[i / 2]) {
            let p = self.heap[i / 2];
            self.place(i, p);
            i /= 2;
        }
        self.place(i, e);
        i != from
    }

    fn down(&mut self, from: usize) {
        let size = self.heap.len() - 1;
        let e = self.heap[from];
        let mut i = from;
        loop {
            let mut j = 2 * i;
            if j > size {
                break;
            }
            if j < size && self.less(self.heap[j + 1], self.heap[j]) {
                j += 1;
            }
            if !self.less(self.heap[j], e) {
                break;
            }
            let c = self.heap[j];
            self.place(i, c);
            i = j;
        }
        self.place(i, e);
    }

    /// Adds `e` with `cost`, or sets its cost if it is in the heap.
    pub(crate) fn set(&mut self, e: usize, cost: f64) {
        self.cost[e] = cost;
        if self.contains(e) {
            let pos = self.at[e];
            if !self.up(pos) {
                self.down(pos);
            }
        } else {
            self.heap.push(e);
            let last = self.heap.len() - 1;
            self.at[e] = last;
            self.up(last);
        }
    }

    /// Removes and returns the element of the smallest cost.
    pub(crate) fn pop(&mut self) -> Option<usize> {
        if self.is_empty() {
            return None;
        }
        let top = self.heap[1];
        let last = self.heap.pop().expect("an element");
        self.at[top] = 0;
        if self.heap.len() > 1 {
            self.place(1, last);
            self.down(1);
        }
        Some(top)
    }
}

// Portions ported from Kuzu (<https://github.com/kuzudb/kuzu>, commit
// `89f0263`): MIT License, Copyright (c) 2022-2025 Kùzu Inc.
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be included
// in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! Join order of one connected pattern component (rmp #44; [TS-20]
//! Planner): which node to start from and in which order to expand its
//! edges.
//!
//! * **Plans** are left-deep: a start node (a scan, a seek, or a node an
//!   earlier statement bound), then one edge at a time, each touching a
//!   node already covered (an `Expand`, or an `ExpandInto` when both
//!   endpoints are covered). lpg has no join operator between two
//!   subplans, so bushy plans are not enumerated.
//! * **Cardinality** of a set `S` of edges with node set `N(S)` is
//!   `Π n(v) · Π p(e)`: `n(v)` the node's estimate after its own filters
//!   (1 for a bound node), `p(e)` the probability that an edge of its
//!   type joins two given nodes (the estimate model of
//!   [`super::Estimates`]). It does not depend on the order.
//! * **Cost** of a plan is the sum of the cardinalities of its prefixes,
//!   the start included (TS-20: "the sum of intermediate cardinalities").
//! * **Exact** dynamic programming over connected edge subsets up to
//!   [`MAX_EXACT`] edges: `best(S) = min over e of best(S − e) + card(S)`,
//!   with `S − e` connected and touching `e`. Above, a greedy extension:
//!   the cheapest first edge, then repeatedly the adjacent edge with the
//!   smallest resulting cardinality. Kuzu plans levels up to 7
//!   relationships exactly and the larger ones approximately
//!   (`MAX_LEVEL_TO_PLAN_EXACTLY = 7`,
//!   `src/include/planner/subplans_table.h:11`;
//!   `src/planner/plan/plan_join_order.cpp:136-160, 174-176`): the
//!   threshold and the fallback are ported from there. Grafeo @ `3c23dbe`
//!   `crates/grafeo-engine/src/query/optimizer/join_order.rs` (DPccp over
//!   bushy join trees) was studied and not copied: its plans need a join
//!   operator between subplans, which lpg does not have (Simplicity).
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::HashMap;

// `std`'s atomic, not the facade's: a static counter outside any model,
// and `loom`'s atomics cannot initialise a static (no `const fn new`).
use std::sync::atomic::{AtomicU64, Ordering};

/// The largest number of edges planned exactly.
pub(crate) const MAX_EXACT: usize = 7;

/// How many components the greedy path planned (tests count it).
pub(crate) static GREEDY_PLANS: AtomicU64 = AtomicU64::new(0);

/// A connected component to order: node estimates and edges.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Graph {
    /// `n(v)` of each node.
    pub(crate) nodes: Vec<f64>,
    /// Whether each node is bound by the input (a start without a scan).
    pub(crate) bound: Vec<bool>,
    /// The edges: endpoints and `p(e)`.
    pub(crate) edges: Vec<(usize, usize, f64)>,
}

/// One step of a plan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Step {
    /// The edge.
    pub(crate) edge: usize,
    /// The covered endpoint it is expanded from.
    pub(crate) from: usize,
    /// Whether the other endpoint is covered too (`ExpandInto`).
    pub(crate) into: bool,
}

/// An ordered plan and its cost.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Order {
    /// The start node.
    pub(crate) start: usize,
    /// The expansions.
    pub(crate) steps: Vec<Step>,
    /// The cost.
    pub(crate) cost: f64,
}

impl Graph {
    /// The node set of an edge set.
    fn nodes_of(&self, set: u64) -> u64 {
        let mut m = 0u64;
        for (i, &(a, b, _)) in self.edges.iter().enumerate() {
            if set & (1 << i) != 0 {
                m |= 1 << a | 1 << b;
            }
        }
        m
    }

    /// The starts a plan may take: the bound nodes if there are any (a
    /// scan would be a product with the input), else every node.
    fn starts(&self) -> Vec<usize> {
        let b: Vec<usize> = (0..self.nodes.len()).filter(|&v| self.bound[v]).collect();
        if b.is_empty() {
            (0..self.nodes.len()).collect()
        } else {
            b
        }
    }

    /// The cost of a given order (no feasibility check beyond the steps'
    /// own), for the exhaustive enumeration of the tests.
    #[cfg(test)]
    pub(crate) fn cost_of(&self, start: usize, edges: &[usize]) -> Option<f64> {
        let mut p = Prefix::new(self, start);
        for &e in edges {
            if !p.touches(e) {
                return None;
            }
            p.add(e);
        }
        Some(p.cost)
    }

    /// `card(S)` of a plan started at `start`: the start node counts with
    /// its own estimate even when no edge covers it yet.
    fn card_from(&self, start: usize, set: u64) -> f64 {
        let nodes = self.nodes_of(set) | 1 << start;
        let mut c = 1.0;
        for (v, n) in self.nodes.iter().enumerate() {
            if nodes & (1 << v) != 0 {
                c *= if self.bound[v] { 1.0 } else { *n };
            }
        }
        for (i, &(_, _, p)) in self.edges.iter().enumerate() {
            if set & (1 << i) != 0 {
                c *= p;
            }
        }
        c
    }

    /// The estimate of node `v`: 1 when the input binds it.
    fn node(&self, v: usize) -> f64 {
        if self.bound[v] { 1.0 } else { self.nodes[v] }
    }

    /// The plan that expands `edges` in this order from `start`.
    fn plan(&self, start: usize, edges: &[usize]) -> Order {
        let mut p = Prefix::new(self, start);
        let steps = edges.iter().map(|&e| p.add(e)).collect();
        Order {
            start,
            steps,
            cost: p.cost,
        }
    }
}

/// A plan being extended: the nodes it covers, the cardinality of its
/// last prefix and its cost. Its size is not limited, and an extension
/// changes the cardinality by the factors of the added edge and of the
/// node it covers, so that it costs no pass over the prefix (rmp #384:
/// 64-bit masks gave a wrong plan from 64 nodes on). PostgreSQL's
/// `Relids` likewise grow with the query (R-PG `src/backend/nodes/bitmapset.c`),
/// where Kuzu refuses more than `MAX_NUM_QUERY_VARIABLES = 64`
/// (`src/include/binder/query/query_graph.h:11`).
struct Prefix<'g> {
    g: &'g Graph,
    covered: Vec<bool>,
    card: f64,
    cost: f64,
}

impl<'g> Prefix<'g> {
    /// The plan of the start `v` alone.
    fn new(g: &'g Graph, v: usize) -> Prefix<'g> {
        let mut covered = vec![false; g.nodes.len()];
        covered[v] = true;
        Prefix {
            g,
            covered,
            card: g.node(v),
            cost: g.node(v),
        }
    }

    /// Whether edge `e` touches a covered node.
    fn touches(&self, e: usize) -> bool {
        let (a, b, _) = self.g.edges[e];
        self.covered[a] || self.covered[b]
    }

    /// The factor by which adding edge `e` multiplies the cardinality.
    fn factor(&self, e: usize) -> f64 {
        let (a, b, p) = self.g.edges[e];
        let new = |v: usize| if self.covered[v] { 1.0 } else { self.g.node(v) };
        p * new(a) * if a == b { 1.0 } else { new(b) }
    }

    /// Adds edge `e` and returns its step.
    fn add(&mut self, e: usize) -> Step {
        self.card *= self.factor(e);
        self.cost += self.card;
        let (a, b, _) = self.g.edges[e];
        let from = if self.covered[a] { a } else { b };
        let other = if from == a { b } else { a };
        let into = self.covered[other];
        self.covered[a] = true;
        self.covered[b] = true;
        Step {
            edge: e,
            from,
            into,
        }
    }
}

/// The cheapest order of a connected component (module documentation);
/// `None` when `g` is not connected, which has none.
pub(crate) fn order(g: &Graph) -> Option<Order> {
    let k = g.edges.len();
    if g.nodes.len() > k + 1 {
        return None;
    }
    if k == 0 {
        let start = g
            .starts()
            .into_iter()
            .min_by(|&a, &b| g.node(a).total_cmp(&g.node(b)))?;
        return Some(g.plan(start, &[]));
    }
    if k > MAX_EXACT {
        GREEDY_PLANS.fetch_add(1, Ordering::Relaxed);
        return greedy(g);
    }
    exact(g)
}

/// Exact dynamic programming over (start, connected edge subset). At most
/// [`MAX_EXACT`] connected edges have at most [`MAX_EXACT`] + 1 nodes, so
/// `u64` masks hold both sets.
fn exact(g: &Graph) -> Option<Order> {
    let k = g.edges.len();
    let mut best_order: Option<Order> = None;
    for start in g.starts() {
        // best[set] = (cost, last edge, previous set) for plans from start.
        let mut best: HashMap<u64, (f64, usize, u64)> = HashMap::new();
        let full = (1u64 << k) - 1;
        let start_cost = g.node(start);
        // Subsets in order of size, so every predecessor is done first.
        let mut sets: Vec<u64> = (1..=full).collect();
        sets.sort_by_key(|s| s.count_ones());
        for set in sets {
            let mut found: Option<(f64, usize, u64)> = None;
            for e in 0..k {
                if set & (1 << e) == 0 {
                    continue;
                }
                let prev = set & !(1 << e);
                let prev_cost = if prev == 0 {
                    start_cost
                } else {
                    match best.get(&prev) {
                        Some(&(c, _, _)) => c,
                        None => continue,
                    }
                };
                let covered = g.nodes_of(prev) | 1 << start;
                let (a, b, _) = g.edges[e];
                if covered & (1 << a | 1 << b) == 0 {
                    continue;
                }
                let c = prev_cost + g.card_from(start, set);
                if found.is_none_or(|(fc, _, _)| c < fc) {
                    found = Some((c, e, prev));
                }
            }
            if let Some(f) = found {
                best.insert(set, f);
            }
        }
        if let Some(&(cost, _, _)) = best.get(&full) {
            let mut edges = Vec::new();
            let mut set = full;
            while set != 0 {
                let (_, e, prev) = best[&set];
                edges.push(e);
                set = prev;
            }
            edges.reverse();
            if best_order.as_ref().is_none_or(|o| cost < o.cost) {
                best_order = Some(g.plan(start, &edges));
            }
        }
    }
    best_order
}

/// Greedy extension (Kuzu's approximate levels).
fn greedy(g: &Graph) -> Option<Order> {
    let mut best: Option<Order> = None;
    for start in g.starts() {
        let mut p = Prefix::new(g, start);
        let mut left: Vec<usize> = (0..g.edges.len()).collect();
        let mut steps = Vec::with_capacity(left.len());
        while let Some((at, _)) = left
            .iter()
            .enumerate()
            .filter(|(_, e)| p.touches(**e))
            .map(|(at, e)| (at, p.card * p.factor(*e)))
            .min_by(|(_, x), (_, y)| x.total_cmp(y))
        {
            steps.push(p.add(left.remove(at)));
        }
        if left.is_empty() && best.as_ref().is_none_or(|o| p.cost < o.cost) {
            best = Some(Order {
                start,
                steps,
                cost: p.cost,
            });
        }
    }
    best
}

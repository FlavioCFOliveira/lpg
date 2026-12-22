//! The matching, covering, cliques and colouring family (rmp #68):
//! ALG-161 maximum and maximal matching, ALG-163 bipartite matching,
//! ALG-169 maximal cliques, ALG-171 clique counting, ALG-173 greedy
//! colouring, ALG-174 DSatur colouring, ALG-176 K-1 colouring, ALG-177
//! greedy feedback arc set, ALG-178 set cover. 171 and 176 are parallel;
//! the others run on one worker. The undirected entries read the simple
//! graph ([`super::kernels::Simple`]): parallel edges once, no
//! self-loops.
//!
//! * **161** calls petgraph 0.8.3's `maximum_matching` (Gabow's
//!   algorithm, maximum cardinality) or, with `greedy`, `greedy_matching`
//!   (`matching.rs:373`, `:211`) on a petgraph `UnGraph` of the simple
//!   graph; a self-loop would let a node match itself. Rows: each matched
//!   pair, the smaller node first, in node order.
//! * **163** ports MAGE @ `c72636014a8b`
//!   `cpp/bipartite_matching_module/algorithm/bipartite_matching.cpp`
//!   (Apache-2.0, see `LICENSE-APACHE`; Memgraph Ltd., no copyright line
//!   in the file): a two-colouring by breadth-first search (a self-loop or
//!   an odd cycle gives 0, as MAGE returns), then Kuhn's augmenting paths
//!   from each node of colour 0. Modified: the depth-first augmenting
//!   search runs on an explicit stack; sides are the colours, not MAGE's
//!   renumbered edge ends.
//! * **169** copies petgraph's `maximal_cliques` (`maximal_cliques.rs`,
//!   Bron-Kerbosch with the pivot of most neighbours; MIT, licence text in
//!   [`super::projection`]). Modified: sorted vectors instead of hash
//!   sets, so the order of the cliques is fixed (the pivot is the first
//!   node of most neighbours); each clique is a row charged as it is
//!   found (TS-25 exponential outputs); no clique for the empty
//!   projection, as NetworkX's `find_cliques` (petgraph returns the empty
//!   clique; rmp #71).
//! * **171** (parallel; no permissive source, written here) counts, for
//!   each node `v`, the cliques of `k − 1` nodes among its neighbours, by
//!   enumerating the cliques of increasing node index; each block counts
//!   its own nodes, so no count is shared. `counts[i]` is the number of
//!   cliques of `i + 3` nodes holding the node, trailing zeros left out,
//!   and `globalCount[i]` the number of cliques of `i + 3` nodes, as GDS
//!   2026.09.0 reports them (measured on karate: `[45, 11, 2]`). GDS fails
//!   on a projection with self-loops or parallel edges (measured:
//!   `ArrayIndexOutOfBoundsException`, `NegativeArraySizeException`); lpg
//!   counts the cliques of its simple graph.
//! * **173** ports NetworkX's `greedy_color` strategies
//!   (`algorithms/coloring/greedy_coloring.py`, BSD-3-Clause, "Copyright
//!   (c) 2004-2024, NetworkX Developers", licence text below): nodes in the
//!   strategy's order each take the smallest colour no coloured neighbour
//!   has. Modified: where NetworkX takes an arbitrary element of a set,
//!   lpg takes the smallest index; `random_sequential` shuffles with the
//!   run's generator (TS-25 Randomness), so its order differs from
//!   NetworkX's. Under MAGE's name and columns; a `parameters` key other
//!   than `strategy` (MAGE's metaheuristic keys) fails with 22N11 (TS-25
//!   item B); `edge_property` has no effect.
//! * **174** ports petgraph's `dsatur_coloring` (`coloring.rs:63`, MIT,
//!   licence text in [`super::projection`]) on the undirected projection,
//!   with every structure sized and reserved before it is filled (rmp
//!   #175; [`dsatur_coloring`]).
//! * **176** (parallel; written here): GDS's `k1coloring/` (studied)
//!   colours speculatively and repairs conflicts, so its result depends
//!   on thread timing. lpg colours by Jones and Plassmann's rounds with
//!   the largest-degree-first priority (degree in the simple graph, then
//!   the smaller index): in a round, by blocks reading the last round,
//!   each uncoloured node all of whose higher-priority neighbours are
//!   coloured takes the smallest colour none of its coloured neighbours
//!   has; two such nodes are never adjacent, so no conflict arises, and
//!   the colouring equals the sequential greedy colouring in priority
//!   order at every `concurrency`. Both directions of every edge count.
//!   `ranIterations` is 1 (one colouring pass, no repair) and
//!   `didConverge` true; `maxIterations` and `batchSize` have no effect;
//!   `minCommunitySize` keeps the rows of the colours with at least that
//!   many nodes. References: LAGraph @ `7543de1f3103`
//!   `LAGraph_coloring_independent_set.c` (BSD-2-Clause, method studied)
//!   colours independent sets by rounds. Measured on the fixtures (rmp
//!   #68): lpg uses 5, 5, 4 and 7 colours on karate, zipf60, uniform60 and
//!   zipf300, GDS at `concurrency` 1 uses 6, 6, 5 to 6 and 11.
//! * **177** calls petgraph's `greedy_feedback_arc_set` (Eades, Lin and
//!   Smyth; `feedback_arc_set.rs:73`) on a petgraph `DiGraph` of the
//!   projection's edges in the run's orientation, in forward order; the
//!   projection does not satisfy the function's `GraphIndex` bound, so it
//!   is not called on the projection directly.
//! * **178** is the greedy set cover: MAGE's "greedy" solver
//!   (`python/mage/constraint_programming/solver.py:119-141`) takes the
//!   sets in a random order until the elements are covered, so its result
//!   is not reproducible; lpg takes, while an element is uncovered, the
//!   set covering the most uncovered elements (ties: first listed), the
//!   classic greedy algorithm. `element_vertexes[i]` belongs to
//!   `set_vertexes[i]`, as in MAGE (`python/set_cover.py`).
//!
//! NetworkX's licence (`LICENSE.txt`, BSD-3-Clause):
//!
//! > Copyright (c) 2004-2024, NetworkX Developers
//! > Aric Hagberg <hagberg@lanl.gov>
//! > Dan Schult <dschult@colgate.edu>
//! > Pieter Swart <swart@lanl.gov>
//! > All rights reserved.
//! >
//! > Redistribution and use in source and binary forms, with or without
//! > modification, are permitted provided that the following conditions
//! > are met:
//! >
//! > * Redistributions of source code must retain the above copyright
//! >   notice, this list of conditions and the following disclaimer.
//! > * Redistributions in binary form must reproduce the above copyright
//! >   notice, this list of conditions and the following disclaimer in the
//! >   documentation and/or other materials provided with the
//! >   distribution.
//! > * Neither the name of the NetworkX Developers nor the names of its
//! >   contributors may be used to endorse or promote products derived
//! >   from this software without specific prior written permission.
//! >
//! > THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
//! > "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! > LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
//! > A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
//! > OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
//! > SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
//! > LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
//! > DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
//! > THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
//! > (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
//! > OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use petgraph::graph::{DiGraph, NodeIndex, UnGraph};
use petgraph::visit::EdgeRef;
use rand::RngExt;

use super::config::{Def, Key, NODE_WRITE, REL_WRITE, Ty};
use super::kernels::{self, Simple, id_value};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, with_projection};
use super::sched::rng;
use super::{
    Arg, ArgDefault, EDGE_PROP_WRITE_COLUMNS, Entry, OutRows, Output, REL_WRITE_COLUMNS, Run,
    WriteKind,
};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

/// ALG-161: `gds.maximumMatching.stream`, `.write`.
pub(crate) const MAXIMUM_MATCHING: Entry = Entry {
    algs: &[161],
    stream: "gds.maximumMatching.stream",
    write: Some("gds.maximumMatching.write"),
    keys: &[Key::new("greedy", Ty::Bool, Def::Bool(false))],
    undirected: true,
    stream_columns: &["node1", "node2"],
    write_columns: REL_WRITE_COLUMNS,
    run: run_maximum_matching,
    write_keys: REL_WRITE,
    write_kind: WriteKind::Rels { src: 0, dst: 1 },
    ..Entry::BASE
};

/// ALG-163: `bipartite_matching.max` (MAGE; no write mode).
pub(crate) const BIPARTITE_MATCHING: Entry = Entry {
    algs: &[163],
    stream: "bipartite_matching.max",
    undirected: true,
    stream_columns: &["maximum_bipartite_matching"],
    run: run_bipartite_matching,
    ..Entry::BASE
};

/// ALG-169: `gds.maximalCliques.stream`.
pub(crate) const MAXIMAL_CLIQUES: Entry = Entry {
    algs: &[169],
    stream: "gds.maximalCliques.stream",
    undirected: true,
    stream_columns: &["cliqueId", "nodeIds"],
    run: run_maximal_cliques,
    ..Entry::BASE
};

/// ALG-171: `gds.cliqueCounting.stream`, `.write`.
pub(crate) const CLIQUE_COUNTING: Entry = Entry {
    algs: &[171],
    stream: "gds.cliqueCounting.stream",
    write: Some("gds.cliqueCounting.write"),
    parallel: true,
    undirected: true,
    stream_columns: &["nodeId", "counts"],
    write_columns: &[
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "globalCount",
        "configuration",
    ],
    run: run_clique_counting,
    ..Entry::BASE
};

/// ALG-173: `graph_coloring.color_graph` (MAGE name; no write mode).
pub(crate) const GREEDY_COLORING: Entry = Entry {
    algs: &[173],
    stream: "graph_coloring.color_graph",
    randomised: true,
    undirected: true,
    stream_columns: &["node", "color"],
    run: run_greedy_coloring,
    args: &[
        Arg::new("parameters", ArgDefault::Null),
        Arg::new("edge_property", ArgDefault::Str("weight")),
    ],
    ..Entry::BASE
};

/// ALG-174: `gds.dsaturColoring.stream`, `.write`.
pub(crate) const DSATUR: Entry = Entry {
    algs: &[174],
    stream: "gds.dsaturColoring.stream",
    write: Some("gds.dsaturColoring.write"),
    undirected: true,
    stream_columns: &["nodeId", "color"],
    write_columns: &["nodePropertiesWritten", "colorCount", "configuration"],
    run: run_dsatur,
    ..Entry::BASE
};

/// ALG-176: `gds.k1coloring.stream`, `.write`.
pub(crate) const K1_COLORING: Entry = Entry {
    algs: &[176],
    stream: "gds.k1coloring.stream",
    write: Some("gds.k1coloring.write"),
    keys: &[
        Key::new("maxIterations", Ty::Int { min: 1 }, Def::Int(10)),
        Key::new("minCommunitySize", Ty::Int { min: 0 }, Def::Absent),
        Key::new("batchSize", Ty::Int { min: 1 }, Def::Int(10_000)),
    ],
    parallel: true,
    stream_columns: &["nodeId", "color"],
    write_columns: &[
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "nodeCount",
        "colorCount",
        "ranIterations",
        "didConverge",
        "configuration",
    ],
    run: run_k1_coloring,
    ..Entry::BASE
};

/// ALG-177: `gds.greedyFeedbackArcSet.stream`, `.write`.
pub(crate) const FEEDBACK_ARC_SET: Entry = Entry {
    algs: &[177],
    stream: "gds.greedyFeedbackArcSet.stream",
    write: Some("gds.greedyFeedbackArcSet.write"),
    stream_columns: &["sourceNode", "targetNode", "relationshipId"],
    write_columns: EDGE_PROP_WRITE_COLUMNS,
    run: run_feedback_arc_set,
    write_keys: NODE_WRITE,
    write_kind: WriteKind::EdgeFlag { edge: 2 },
    ..Entry::BASE
};

/// ALG-178: `set_cover.greedy` (MAGE; no write mode).
pub(crate) const SET_COVER: Entry = Entry {
    algs: &[178],
    stream: "set_cover.greedy",
    stream_columns: &["containing_set"],
    run: run_set_cover,
    args: &[
        Arg::new("element_vertexes", ArgDefault::Required),
        Arg::new("set_vertexes", ArgDefault::Required),
    ],
    ..Entry::BASE
};

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

/// A petgraph `UnGraph` of the simple graph `s`.
fn ungraph(s: &Simple) -> UnGraph<(), ()> {
    let n = s.len();
    let mut g = UnGraph::with_capacity(n, s.entries() / 2);
    for _ in 0..n {
        g.add_node(());
    }
    for v in 0..n {
        for w in s.of(v) {
            if v < w {
                g.add_edge(NodeIndex::new(v), NodeIndex::new(w), ());
            }
        }
    }
    g
}

/// The colour count of a colouring.
fn color_count(colors: &[usize]) -> usize {
    colors.iter().collect::<BTreeSet<_>>().len()
}

fn run_maximum_matching(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => maximum_matching(p, r))
}

fn maximum_matching<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    r.mem.grow(n * 64 + s.entries() * 48)?;
    let g = ungraph(&s);
    trace!(
        "graph",
        "{:?}",
        g.edge_references()
            .map(|e| (e.source().index(), e.target().index()))
            .collect::<Vec<_>>()
    );
    let m = if r.cfg.bool("greedy") {
        petgraph::algo::greedy_matching(&g)
    } else {
        petgraph::algo::maximum_matching(&g)
    };
    trace!(
        "mate",
        "{:?}",
        (0..n)
            .map(|v| m.mate(NodeIndex::new(v)).map(|w| w.index()))
            .collect::<Vec<_>>()
    );
    let mut rows = OutRows::new();
    for v in 0..n {
        if let Some(w) = m.mate(NodeIndex::new(v))
            && v < w.index()
        {
            r.emit(&mut rows, vec![id_value(p, v), id_value(p, w.index())])?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_bipartite_matching(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => bipartite_matching(p, r))
}

/// MAGE's maximum bipartite matching size (module documentation).
pub(crate) fn bipartite_matching_size(s: &Simple, looped: bool) -> usize {
    const NONE: usize = usize::MAX;
    let n = s.len();
    if looped {
        return 0;
    }
    let mut color = vec![NONE; n];
    for start in 0..n {
        if color[start] != NONE {
            continue;
        }
        color[start] = 1;
        let mut queue = VecDeque::from([start]);
        while let Some(v) = queue.pop_front() {
            for w in s.of(v) {
                if color[w] == color[v] {
                    return 0;
                }
                if color[w] == NONE {
                    color[w] = 1 - color[v];
                    queue.push_back(w);
                }
            }
        }
    }
    trace!("colour", "{color:?}");
    // Kuhn's augmenting paths from each node of colour 0.
    let mut matched = vec![NONE; n];
    let mut size = 0;
    let mut visited = vec![false; n];
    for u in (0..n).filter(|v| color[*v] == 0) {
        visited.fill(false);
        visited[u] = true;
        // (left node, next neighbour position); `via[x]` the right node
        // through which left node `x` was reached.
        let mut stack: Vec<(usize, usize)> = vec![(u, 0)];
        let mut via: Vec<usize> = Vec::new();
        let mut found = None;
        while let Some(&mut (x, ref mut next)) = stack.last_mut() {
            let Some(y) = s.of(x).get(*next) else {
                stack.pop();
                via.pop();
                continue;
            };
            *next += 1;
            if matched[y] == NONE {
                found = Some(y);
                break;
            }
            let z = matched[y];
            if !visited[z] {
                visited[z] = true;
                trace!("visit", "{u} {x} {y} {z}");
                via.push(y);
                stack.push((z, 0));
            }
        }
        if let Some(mut y) = found {
            // Flip the path: each left node on the stack takes the right
            // node after it.
            for i in (0..stack.len()).rev() {
                matched[y] = stack[i].0;
                if i > 0 {
                    y = via[i - 1];
                }
            }
            size += 1;
        }
        trace!("search", "{u} {found:?}");
    }
    size
}

fn bipartite_matching<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    r.mem.grow(n * 6 * size_of::<usize>())?;
    let looped = (0..n).any(|v| p.out(v).any(|(w, _)| w.index() == v));
    let size = bipartite_matching_size(&s, looped);
    let mut rows = OutRows::new();
    r.emit(&mut rows, vec![Value::Int(size as i64)])?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_maximal_cliques(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => maximal_cliques(p, r))
}

/// petgraph's Bron-Kerbosch with a pivot (module documentation): calls
/// `found` with each maximal clique, ascending.
fn bron_kerbosch(
    s: &Simple,
    clique: &mut Vec<usize>,
    mut p: Vec<usize>,
    mut x: Vec<usize>,
    found: &mut dyn FnMut(&[usize]) -> Result<(), Error>,
) -> Result<(), Error> {
    if p.is_empty() {
        if x.is_empty() {
            let mut c = clique.clone();
            c.sort_unstable();
            trace!("clique", "{c:?}");
            found(&c)?;
        }
        return Ok(());
    }
    // The pivot: the node of `p` with the most neighbours, the first one.
    let mut u = p[0];
    for v in &p {
        if s.of(*v).len() > s.of(u).len() {
            u = *v;
        }
    }
    trace!("pivot", "{clique:?} {p:?} {x:?} {u}");
    let mut todo: Vec<usize> = p
        .iter()
        .copied()
        .filter(|v| *v == u || !s.adjacent(u, *v))
        .collect();
    while let Some(v) = todo.pop() {
        p.retain(|w| *w != v);
        let nv = s.of(v);
        let next_p: Vec<usize> = p.iter().copied().filter(|w| nv.contains(*w)).collect();
        let next_x: Vec<usize> = x.iter().copied().filter(|w| nv.contains(*w)).collect();
        clique.push(v);
        bron_kerbosch(s, clique, next_p, next_x, found)?;
        clique.pop();
        let at = x.partition_point(|w| *w < v);
        x.insert(at, v);
    }
    Ok(())
}

fn maximal_cliques<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    // The search state: at most `n` levels of two node lists.
    r.mem
        .grow(2 * n * n.min(1024) * size_of::<usize>() + n * size_of::<usize>())?;
    let mut rows = OutRows::new();
    let mut count = 0i64;
    let mut clique = Vec::new();
    // NetworkX's `find_cliques` yields no clique for the empty graph
    // (`clique.py:250-251`); petgraph's search would return the empty one.
    if n > 0 {
        let rows = &mut rows;
        let count = &mut count;
        let r = &mut *r;
        bron_kerbosch(
            &s,
            &mut clique,
            (0..n).collect(),
            Vec::new(),
            &mut |c: &[usize]| {
                if *count % 256 == 0 {
                    r.mem.check_now()?;
                }
                let ids: Vec<Value> = c.iter().map(|v| id_value(p, *v)).collect();
                r.emit(rows, vec![Value::Int(*count), Value::List(ids.into())])?;
                *count += 1;
                Ok(())
            },
        )?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_clique_counting(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => clique_counting(p, r))
}

/// Adds to `counts[k]` each clique of `size + k + 1` nodes extending the
/// clique of `size` nodes whose common neighbours are `cand`, by nodes
/// of increasing index.
fn extend_cliques(s: &Simple, cand: &[usize], size: usize, counts: &mut Vec<u64>) {
    for (i, c) in cand.iter().enumerate() {
        let k = size + 1;
        if k >= 2 {
            if counts.len() < k - 1 {
                counts.resize(k - 1, 0);
            }
            counts[k - 2] += 1;
        }
        let nc = s.of(*c);
        let next: Vec<usize> = cand[i + 1..]
            .iter()
            .copied()
            .filter(|w| nc.contains(*w))
            .collect();
        if !next.is_empty() {
            extend_cliques(s, &next, k, counts);
        }
    }
}

/// The clique counts of each node (module documentation).
pub(crate) fn clique_counts(s: &Simple, r: &mut Run<'_, '_>) -> Result<Vec<Vec<u64>>, Error> {
    let n = s.len();
    let mut out: Vec<Vec<u64>> = r.mem.vec(n, Vec::new())?;
    r.sched.fill(&mut out, |_, range, part| {
        for (o, v) in part.iter_mut().zip(range) {
            // Cliques of `k − 1` nodes among the neighbours: `k − 1 ≥ 2`.
            let mut counts = Vec::new();
            let nv: Vec<usize> = s.of(v).iter().collect();
            extend_cliques(s, &nv, 0, &mut counts);
            trace!("cq", "{v} {counts:?}");
            *o = counts;
        }
    })?;
    Ok(out)
}

fn clique_counting<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let counts = clique_counts(&s, r)?;
    let mut global: Vec<u64> = Vec::new();
    for c in &counts {
        if global.len() < c.len() {
            global.resize(c.len(), 0);
        }
        for (g, x) in global.iter_mut().zip(c) {
            *g += x;
        }
    }
    for (i, g) in global.iter_mut().enumerate() {
        *g /= (i + 3) as u64;
    }
    let ints = |c: &[u64]| {
        Value::List(
            c.iter()
                .map(|x| Value::Int(i64::try_from(*x).unwrap_or(i64::MAX)))
                .collect::<Vec<_>>()
                .into(),
        )
    };
    let mut rows = OutRows::new();
    for (v, c) in counts.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), ints(c)])?;
    }
    Ok(Output::Rows {
        rows,
        extra: vec![("globalCount", ints(&global))],
    })
}

/// The greedy colouring of `s` in `order`.
pub(crate) fn greedy_colors(s: &Simple, order: &[usize]) -> Vec<usize> {
    const NONE: usize = usize::MAX;
    let mut colors = vec![NONE; s.len()];
    let mut used: Vec<bool> = Vec::new();
    for v in order {
        used.clear();
        used.resize(s.of(*v).len() + 1, false);
        for w in s.of(*v) {
            if colors[w] < used.len() {
                used[colors[w]] = true;
            }
        }
        colors[*v] = used.iter().position(|u| !u).unwrap_or(used.len());
        trace!("colour", "{v} {}", colors[*v]);
    }
    colors
}

/// The rows `independent_set` reads in each of its passes: the simple
/// graph's, or an in-memory copy compacted to the remaining nodes after
/// each pass ([`Compact`]; rmp #235).
trait RestRows {
    /// The neighbours of `v` (among the remaining ones, or all of them).
    fn row(&self, v: usize) -> impl Iterator<Item = usize> + '_;
    /// Drops from the rows of `remaining` (ascending) every neighbour no
    /// longer in the rest; the on-disk rows stay as they are.
    fn compact(&mut self, in_rest: &[bool], remaining: &[usize]);
}

impl RestRows for &Simple {
    fn row(&self, v: usize) -> impl Iterator<Item = usize> + '_ {
        self.of(v).iter()
    }

    fn compact(&mut self, _: &[bool], _: &[usize]) {}
}

/// The simple graph's rows in memory, node `v`'s neighbours at
/// `adj[beg[v]..end[v]]`, laid out by ascending node; compacting keeps
/// the remaining nodes' rows in that order, in place (rmp #235).
pub(crate) struct Compact {
    beg: Vec<usize>,
    end: Vec<usize>,
    adj: Vec<u32>,
}

impl Compact {
    /// The bytes of the copy of `s`, `None` past `u32` node indexes.
    pub(crate) fn bytes(s: &Simple) -> Option<usize> {
        u32::try_from(s.len()).ok()?;
        (2 * s.len())
            .checked_mul(size_of::<usize>())?
            .checked_add(s.entries().checked_mul(size_of::<u32>())?)
    }

    /// The copy of `s`, read once; `tick` per node.
    ///
    /// # Errors
    ///
    /// `tick`'s error.
    pub(crate) fn build(
        s: &Simple,
        tick: &mut dyn FnMut() -> Result<(), Error>,
    ) -> Result<Compact, Error> {
        let n = s.len();
        let mut c = Compact {
            beg: Vec::with_capacity(n),
            end: Vec::with_capacity(n),
            adj: Vec::with_capacity(s.entries()),
        };
        for v in 0..n {
            tick()?;
            c.beg.push(c.adj.len());
            // The indexes are below `n`, which fits `u32` ([`Self::bytes`]).
            c.adj.extend(s.of(v).iter().map(|w| w as u32));
            c.end.push(c.adj.len());
        }
        Ok(c)
    }
}

impl RestRows for Compact {
    fn row(&self, v: usize) -> impl Iterator<Item = usize> + '_ {
        self.adj[self.beg[v]..self.end[v]]
            .iter()
            .map(|w| *w as usize)
    }

    fn compact(&mut self, in_rest: &[bool], remaining: &[usize]) {
        // Rows are written at or before where they are read: `remaining`
        // ascends and the rows are laid out by ascending node.
        let mut out = 0;
        for &v in remaining {
            let start = out;
            for i in self.beg[v]..self.end[v] {
                let w = self.adj[i];
                if in_rest[w as usize] {
                    self.adj[out] = w;
                    out += 1;
                }
            }
            self.beg[v] = start;
            self.end[v] = out;
        }
    }
}

/// NetworkX's `strategy_independent_set` over `rows` (module
/// documentation; `greedy_coloring.py:106-143` @ `a4dde6c`): maximal
/// independent sets of the remaining nodes, each time the node of fewest
/// neighbours among the nodes still selectable (`left`), the smaller index
/// first. The counts are kept up to date as nodes leave `left` and the
/// queue is ordered by (count, index), so a selection costs O(log n)
/// instead of a scan of `left` with a row read per node (rmp #231). The
/// simple graph is symmetric (the entry runs `UNDIRECTED`), so a node
/// leaving lowers the count of each of its neighbours. Every test reads
/// only the remaining nodes (`left` and `in_rest` are false for the
/// others), so rows compacted to them give the same order (rmp #235).
fn independent_set_order<R: RestRows>(
    rows: &mut R,
    degree: impl Fn(usize) -> usize,
    n: usize,
    tick: &mut dyn FnMut() -> Result<(), Error>,
) -> Result<Vec<usize>, Error> {
    let mut rest_deg: Vec<usize> = (0..n).map(degree).collect();
    let mut in_rest = vec![true; n];
    let mut remaining: Vec<usize> = (0..n).collect();
    let mut left = vec![false; n];
    let mut count = vec![0usize; n];
    let mut queue: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut out = Vec::with_capacity(n);
    let mut set = Vec::new();
    while !remaining.is_empty() {
        for &v in &remaining {
            left[v] = true;
            count[v] = rest_deg[v];
            queue.insert((count[v], v));
        }
        while let Some((_, v)) = queue.pop_first() {
            tick()?;
            set.push(v);
            left[v] = false;
            // Every neighbour of `v` still in `left` leaves it; each
            // lowers its own neighbours' counts (`v`'s neighbours, which
            // all leave, included: harmless).
            for w in rows.row(v) {
                if !left[w] {
                    continue;
                }
                left[w] = false;
                queue.remove(&(count[w], w));
                for y in rows.row(w) {
                    tick()?;
                    if left[y] {
                        queue.remove(&(count[y], y));
                        count[y] -= 1;
                        queue.insert((count[y], y));
                    }
                }
            }
        }
        set.sort_unstable();
        for &v in &set {
            in_rest[v] = false;
        }
        for &v in &set {
            for w in rows.row(v) {
                tick()?;
                if in_rest[w] {
                    rest_deg[w] -= 1;
                }
            }
        }
        remaining.retain(|v| in_rest[*v]);
        rows.compact(&in_rest, &remaining);
        out.append(&mut set);
    }
    Ok(out)
}

/// The node order of NetworkX strategy `name` (module documentation);
/// `Ok(None)` for an unknown name. `tick` is the statement's amortised
/// status check, called by `independent_set` and
/// `saturation_largest_first` per selection and per adjacency entry they
/// read, so a time limit stops them (rmp #223). `independent_set` reads
/// the rows of `compact` when given (rmp #235), else those of `s`.
///
/// # Errors
///
/// `tick`'s error (25N14).
pub(crate) fn strategy_order(
    s: &Simple,
    compact: Option<Compact>,
    name: &str,
    seed: u64,
    tick: &mut dyn FnMut() -> Result<(), Error>,
) -> Result<Option<Vec<usize>>, Error> {
    let n = s.len();
    let degree = |v: usize| s.of(v).len();
    Ok(Some(match name {
        "largest_first" => {
            let mut o: Vec<usize> = (0..n).collect();
            o.sort_by_key(|v| (std::cmp::Reverse(degree(*v)), *v));
            o
        }
        "random_sequential" => {
            let mut o: Vec<usize> = (0..n).collect();
            let mut g = rng(seed, 0);
            for i in (1..n).rev() {
                o.swap(i, g.random_range(0..=i));
            }
            o
        }
        "smallest_last" => {
            let mut deg: Vec<usize> = (0..n).map(degree).collect();
            let mut buckets: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
            for (v, d) in deg.iter().enumerate() {
                buckets.entry(*d).or_default().insert(v);
            }
            let mut removed = vec![false; n];
            let mut out = VecDeque::new();
            for _ in 0..n {
                let (&d, set) = buckets.iter_mut().next().expect("a node");
                let u = set.pop_first().expect("a node");
                if set.is_empty() {
                    buckets.remove(&d);
                }
                out.push_front(u);
                removed[u] = true;
                for w in s.of(u) {
                    if removed[w] {
                        continue;
                    }
                    let dw = deg[w];
                    let set = buckets.get_mut(&dw).expect("a bucket");
                    set.remove(&w);
                    if set.is_empty() {
                        buckets.remove(&dw);
                    }
                    deg[w] -= 1;
                    buckets.entry(dw - 1).or_default().insert(w);
                }
            }
            out.into()
        }
        "independent_set" => match compact {
            Some(mut c) => independent_set_order(&mut c, degree, n, tick)?,
            None => {
                let mut rows = s;
                independent_set_order(&mut rows, degree, n, tick)?
            }
        },
        "connected_sequential_bfs" | "connected_sequential" | "connected_sequential_dfs" => {
            let dfs = name == "connected_sequential_dfs";
            let mut seen = vec![false; n];
            let mut out = Vec::with_capacity(n);
            for source in 0..n {
                if seen[source] {
                    continue;
                }
                seen[source] = true;
                out.push(source);
                if dfs {
                    // NetworkX's `dfs_edges`: each node's neighbours in
                    // order, a node yielded when first reached.
                    let mut stack: Vec<(usize, usize)> = vec![(source, 0)];
                    while let Some(&mut (v, ref mut next)) = stack.last_mut() {
                        match s.of(v).get(*next) {
                            Some(w) => {
                                *next += 1;
                                if !seen[w] {
                                    seen[w] = true;
                                    out.push(w);
                                    stack.push((w, 0));
                                }
                            }
                            None => {
                                stack.pop();
                            }
                        }
                    }
                } else {
                    let mut queue = VecDeque::from([source]);
                    while let Some(v) = queue.pop_front() {
                        for w in s.of(v) {
                            if !seen[w] {
                                seen[w] = true;
                                out.push(w);
                                queue.push_back(w);
                            }
                        }
                    }
                }
            }
            out
        }
        "saturation_largest_first" | "DSATUR" => {
            // NetworkX's `strategy_saturation_largest_first` (module
            // documentation; `greedy_coloring.py:204-248` @ `a4dde6c`): the
            // uncoloured node of the largest (saturation, degree), the
            // smaller index first. The uncoloured nodes are kept in a
            // queue ordered by that key, updated when a neighbour's colour
            // raises a saturation, and the degrees are read once, as
            // petgraph's DSatur ([`dsatur_coloring`]) keeps its keys: a
            // selection costs O(log n) instead of a scan of all nodes
            // reading two rows each (rmp #231).
            const NONE: usize = usize::MAX;
            let deg: Vec<usize> = (0..n).map(degree).collect();
            let mut colors = vec![NONE; n];
            // The colours of each uncoloured node's coloured neighbours.
            let mut distinct: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
            let mut queue: BTreeSet<(usize, usize, std::cmp::Reverse<usize>)> =
                (0..n).map(|v| (0, deg[v], std::cmp::Reverse(v))).collect();
            let mut out = Vec::with_capacity(n);
            while let Some((_, _, std::cmp::Reverse(v))) = queue.pop_last() {
                tick()?;
                // The smallest colour no coloured neighbour has.
                let mut c = 0;
                for x in &distinct[v] {
                    if *x != c {
                        break;
                    }
                    c += 1;
                }
                colors[v] = c;
                distinct[v] = BTreeSet::new();
                out.push(v);
                for w in s.of(v) {
                    tick()?;
                    if colors[w] != NONE {
                        continue;
                    }
                    let before = distinct[w].len();
                    if distinct[w].insert(c) {
                        queue.remove(&(before, deg[w], std::cmp::Reverse(w)));
                        queue.insert((before + 1, deg[w], std::cmp::Reverse(w)));
                    }
                }
            }
            out
        }
        _ => return Ok(None),
    }))
}

/// Test switch: `independent_set` reads the simple graph's rows as if the
/// in-memory copy were refused (rmp #235). Process-wide: the statement
/// runs on its own thread.
#[cfg(test)]
pub(crate) static DISK_ROWS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test probe: how the last `independent_set` call read its rows: 0 not
/// recorded, 1 from the simple graph, 2 in memory.
#[cfg(test)]
pub(crate) static ROWS_IN_MEMORY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
fn disk_rows_forced() -> bool {
    DISK_ROWS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(test))]
fn disk_rows_forced() -> bool {
    false
}

fn run_greedy_coloring(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => greedy_coloring(p, r))
}

fn greedy_coloring<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let mut strategy = "largest_first".to_string();
    match &r.args[0] {
        Value::Null => {}
        Value::Record(fields) => {
            for (k, v) in fields.iter() {
                match (&**k, v) {
                    ("strategy", Value::String(s)) => strategy = s.to_string(),
                    ("strategy", _) => {
                        return Err(Error::new(
                            codes::C22G03,
                            "invalid value type: the parameter strategy must be a string",
                        ));
                    }
                    _ => {
                        return Err(invalid(
                            "the only supported parameter is strategy: graph_coloring.color_graph is greedy colouring",
                        ));
                    }
                }
            }
        }
        _ => {
            return Err(Error::new(
                codes::C22G03,
                "invalid value type: the argument parameters must be a record",
            ));
        }
    }
    if !matches!(r.args[1], Value::String(_) | Value::Null) {
        return Err(Error::new(
            codes::C22G03,
            "invalid value type: the argument edge_property must be a string",
        ));
    }
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    r.mem.grow(n * 16 * size_of::<usize>())?;
    if matches!(strategy.as_str(), "saturation_largest_first" | "DSATUR") {
        // Class C (design Q5 §5.6): each node's set of neighbour colours,
        // up to one B-tree entry per simple-graph entry (64 bytes with its
        // share of a node), reserved before the colouring.
        r.mem
            .grow(n * size_of::<std::collections::BTreeSet<usize>>() + s.entries() * 64)?;
    }
    // `independent_set` reads its rows once per pass: from a copy in
    // memory, compacted after each pass, when the reservation is granted;
    // from the simple graph otherwise (rmp #235).
    let mut compact = None;
    if strategy == "independent_set"
        && !disk_rows_forced()
        && let Some(bytes) = Compact::bytes(&s)
        && r.mem.fits(bytes)
    {
        r.mem.grow(bytes)?;
        let st = &mut *r.mem.st;
        compact = Some(Compact::build(&s, &mut || st.tick())?);
    }
    #[cfg(test)]
    if strategy == "independent_set" {
        ROWS_IN_MEMORY.store(
            1 + u8::from(compact.is_some()),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let st = &mut *r.mem.st;
    let order = strategy_order(&s, compact, &strategy, r.cfg.seed(), &mut || st.tick())?
        .ok_or_else(|| {
            invalid(
                "the parameter strategy must be one of largest_first, random_sequential, \
                 smallest_last, independent_set, connected_sequential_bfs, \
                 connected_sequential_dfs, connected_sequential, saturation_largest_first, DSATUR",
            )
        })?;
    trace!("order", "{order:?}");
    let colors = greedy_colors(&s, &order);
    let mut rows = OutRows::new();
    for (v, c) in colors.iter().enumerate() {
        r.emit(&mut rows, vec![Value::Node(p.id(v)), Value::Int(*c as i64)])?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// A heap entry of [`dsatur_coloring`]: petgraph's `MaxScored` (0.8.3
/// `src/scored.rs`, MIT, licence text in [`super::projection`]) on a
/// `(saturation, degree)` key: the largest key first, the node not
/// compared.
#[derive(Debug, Clone, Copy)]
struct DsMax<I>((usize, usize), I);

impl<I> PartialEq for DsMax<I> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<I> Eq for DsMax<I> {}

impl<I> PartialOrd for DsMax<I> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<I> Ord for DsMax<I> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

/// DSatur: each node's colour and the number of colours. Ported from
/// petgraph 0.8.3 `src/algo/coloring.rs` (`dsatur_coloring`; MIT, licence
/// text in [`super::projection`]; rmp #175): the same heap, pushes and
/// pops, so the same colours. Modified so that every structure is sized
/// before it is filled, reserved first: the heap at its number of pushes,
/// one per node and one per edge entry (each node is coloured once and
/// pushes each neighbour, so the count does not depend on the data); each
/// node's distinct neighbour colours as an ascending vector of at most its
/// degree, instead of a hash set; dense arrays instead of petgraph's map
/// and visit map.
///
/// # Errors
///
/// As [`Mem::grow`].
fn dsatur_coloring<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
) -> Result<(Vec<usize>, usize), Error> {
    use petgraph::visit::{IntoEdges, IntoNeighbors};
    let n = p.node_count();
    mem.grow(n * size_of::<usize>())?;
    let degree: Vec<usize> = (0..n).map(|v| p.edges(I::new(v)).count()).collect();
    let entries: usize = degree.iter().sum();
    let pushes = n + entries;
    mem.grow(
        n * (size_of::<usize>() + size_of::<bool>() + size_of::<Vec<usize>>())
            + pushes * size_of::<DsMax<I>>()
            + entries * size_of::<usize>(),
    )?;
    let mut queue = std::collections::BinaryHeap::with_capacity(pushes);
    let mut colour = vec![0usize; n];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut seen = vec![false; n];
    let mut max_color = 0;
    for (v, d) in degree.iter().enumerate() {
        queue.push(DsMax((0, *d), I::new(v)));
    }
    while let Some(DsMax(_, node)) = queue.pop() {
        let v = node.index();
        if seen[v] {
            continue;
        }
        seen[v] = true;
        // The smallest colour not among the ascending distinct colours.
        let mut color = 0;
        for c in &adj[v] {
            if *c != color {
                break;
            }
            color += 1;
        }
        colour[v] = color;
        max_color = max_color.max(color);
        for nbor in p.neighbors(node) {
            let u = nbor.index();
            let a = &mut adj[u];
            if let Err(i) = a.binary_search(&color) {
                if a.capacity() == 0 {
                    // At most one colour per edge entry of `u`.
                    a.reserve_exact(degree[u]);
                }
                a.insert(i, color);
            }
            queue.push(DsMax((a.len(), degree[u]), nbor));
        }
    }
    Ok((colour, max_color + 1))
}

fn run_dsatur(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => dsatur(p, r))
}

fn dsatur<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let (colored, count) = dsatur_coloring(p, r.mem)?;
    trace!(
        "dsatur",
        "{:?} {count}",
        colored.iter().map(|c| Some(*c)).collect::<Vec<_>>()
    );
    let mut rows = OutRows::new();
    for (v, c) in colored.iter().enumerate() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c as i64)])?;
    }
    let count = if n == 0 { 0 } else { count };
    Ok(Output::Rows {
        rows,
        extra: vec![("colorCount", Value::Int(count as i64))],
    })
}

fn run_k1_coloring(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => k1_coloring(p, r))
}

/// ALG-176's Jones-Plassmann rounds (module documentation): the colours
/// and the number of rounds.
pub(crate) fn jones_plassmann(
    s: &Simple,
    r: &mut Run<'_, '_>,
) -> Result<(Vec<usize>, usize), Error> {
    const NONE: usize = usize::MAX;
    let n = s.len();
    let first = |a: usize, b: usize| {
        let (da, db) = (s.of(a).len(), s.of(b).len());
        da > db || (da == db && a < b)
    };
    let mut colors = r.mem.vec(n, NONE)?;
    let mut next = r.mem.vec(n, NONE)?;
    let mut rounds = 0;
    let mut left = n;
    while left > 0 {
        rounds += 1;
        let prev = &colors;
        let done = r.sched.fill(&mut next, |_, range, out| {
            let mut done = 0usize;
            let mut used: Vec<bool> = Vec::new();
            for (o, v) in out.iter_mut().zip(range) {
                *o = prev[v];
                if prev[v] != NONE {
                    continue;
                }
                let nv = s.of(v);
                if nv.iter().any(|w| prev[w] == NONE && first(w, v)) {
                    continue;
                }
                used.clear();
                used.resize(nv.len() + 1, false);
                for w in nv {
                    if prev[w] < used.len() {
                        used[prev[w]] = true;
                    }
                }
                *o = used.iter().position(|u| !u).unwrap_or(used.len());
                done += 1;
            }
            done
        })?;
        std::mem::swap(&mut colors, &mut next);
        trace!(
            "round",
            "{rounds} {:?}",
            (0..n)
                .filter(|v| colors[*v] != NONE && next[*v] == NONE)
                .map(|v| (v, colors[v]))
                .collect::<Vec<_>>()
        );
        left -= done.iter().sum::<usize>();
        r.mem.check_now()?;
    }
    Ok((colors, rounds))
}

fn k1_coloring<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple_undirected(p, r.mem)?;
    let n = p.node_count();
    let (colors, _) = jones_plassmann(&s, r)?;
    let mut size: BTreeMap<usize, usize> = BTreeMap::new();
    for c in &colors {
        *size.entry(*c).or_default() += 1;
    }
    let min = match r.cfg.get("minCommunitySize") {
        Value::Int(m) => usize::try_from(*m).unwrap_or(0),
        _ => 0,
    };
    let mut rows = OutRows::new();
    for (v, c) in colors.iter().enumerate() {
        if size[c] >= min {
            r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c as i64)])?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("nodeCount", Value::Int(n as i64)),
            ("colorCount", Value::Int(color_count(&colors) as i64)),
            ("ranIterations", Value::Int(i64::from(n > 0))),
            ("didConverge", Value::Bool(true)),
        ],
    })
}

fn run_feedback_arc_set(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => feedback_arc_set(p, r))
}

fn feedback_arc_set<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let m: usize = (0..n).map(|v| p.out_degree(v)).sum();
    r.mem.grow(n * 128 + m * 96)?;
    let mut g: DiGraph<(), usize> = DiGraph::with_capacity(n, m);
    for _ in 0..n {
        g.add_node(());
    }
    for u in 0..n {
        for (v, slot) in p.out(u) {
            g.add_edge(NodeIndex::new(u), NodeIndex::new(v.index()), slot);
        }
    }
    let mut rows = OutRows::new();
    trace!(
        "graph",
        "{:?}",
        g.edge_references()
            .map(|e| (e.source().index(), e.target().index()))
            .collect::<Vec<_>>()
    );
    let arcs: Vec<(usize, usize, usize)> = petgraph::algo::greedy_feedback_arc_set(&g)
        .map(|e| (e.source().index(), e.target().index(), *e.weight()))
        .collect();
    trace!(
        "arcs",
        "{:?}",
        arcs.iter().map(|(u, v, _)| (*u, *v)).collect::<Vec<_>>()
    );
    for (u, v, slot) in arcs {
        r.emit(
            &mut rows,
            vec![
                id_value(p, u),
                id_value(p, v),
                Value::Int(p.edge_id(slot).cast_signed()),
            ],
        )?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_set_cover(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let ids = |v: &Value, what: &str| -> Result<Vec<u64>, Error> {
        match v {
            Value::List(l) => l
                .iter()
                .map(|x| match x {
                    Value::Node(id) => Ok(*id),
                    _ => Err(Error::new(
                        codes::C22G03,
                        format!("invalid value type: {what} must be a list of nodes"),
                    )),
                })
                .collect(),
            _ => Err(Error::new(
                codes::C22G03,
                format!("invalid value type: {what} must be a list of nodes"),
            )),
        }
    };
    let elements = ids(&r.args[0], "element_vertexes")?;
    let sets = ids(&r.args[1], "set_vertexes")?;
    let pairs = elements.len().min(sets.len());
    r.mem.grow(pairs * 64)?;
    let cover = greedy_cover(&elements[..pairs], &sets[..pairs], &|| r.sched.go_on());
    r.sched.status()?;
    let mut rows = OutRows::new();
    for s in cover {
        r.emit(&mut rows, vec![Value::Node(s)])?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// The classic greedy set cover (module documentation): the sets taken,
/// in order.
///
/// `go_on` is asked in the outer loop and ends the work early with an
/// unfinished result, which the caller then discards
/// ([`super::sched::Sched::go_on`], rmp #417).
pub(crate) fn greedy_cover(elements: &[u64], sets: &[u64], go_on: &dyn Fn() -> bool) -> Vec<u64> {
    let mut order: Vec<u64> = Vec::new();
    let mut members: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    for (e, s) in elements.iter().zip(sets) {
        if !members.contains_key(s) {
            order.push(*s);
        }
        members.entry(*s).or_default().insert(*e);
    }
    let mut uncovered: BTreeSet<u64> = elements.iter().copied().collect();
    let mut out = Vec::new();
    while !uncovered.is_empty() && go_on() {
        let mut best: Option<(usize, u64)> = None;
        for s in &order {
            let gain = members[s].intersection(&uncovered).count();
            if gain > 0 && best.is_none_or(|(g, _)| gain > g) {
                best = Some((gain, *s));
            }
        }
        let Some((_gain, s)) = best else {
            break;
        };
        trace!("pick", "{s} {_gain}");
        for e in &members[&s] {
            uncovered.remove(e);
        }
        out.push(s);
    }
    out
}

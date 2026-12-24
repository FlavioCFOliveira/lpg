//! The matching, covering, cliques and colouring family (rmp #68):
//! ALG-161 maximum and maximal matching, ALG-163 bipartite matching,
//! ALG-169 maximal cliques, ALG-171 clique counting, ALG-173 greedy
//! colouring, ALG-174 DSatur colouring, ALG-176 K-1 colouring, ALG-177
//! greedy feedback arc set, ALG-178 set cover. 171 and 176 are parallel;
//! the others run on one worker. The undirected entries read the simple
//! graph ([`super::kernels::Simple`]): parallel edges once, no
//! self-loops.
//!
//! * **161** copies petgraph 0.8.3's `maximum_matching` (Gabow's
//!   algorithm, maximum cardinality) and, for `greedy`, `greedy_matching`
//!   (`src/algo/matching.rs:373`, `:211`; MIT, licence text in
//!   [`super::projection`]), over a petgraph `UnGraph` of the simple
//!   graph; a self-loop would let a node match itself. Modified (rmp
//!   #417): the status check runs inside, node indexes instead of the
//!   graph traits, and loops instead of the recursions along a path.
//!   Rows: each matched pair, the smaller node first, in node order.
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
//! * **177** copies petgraph 0.8.3's `greedy_feedback_arc_set` (Eades, Lin
//!   and Smyth; `src/algo/feedback_arc_set.rs:73`; MIT, licence text in
//!   [`super::projection`]) over the projection's edges in the run's
//!   orientation, in forward order. Modified (rmp #417): the status check
//!   runs inside, and the adjacency, the degrees and the linked lists are
//!   arrays by node instead of maps and a vector per node.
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
use std::sync::{Mutex, PoisonError};

use petgraph::graph::{NodeIndex, UnGraph};
use petgraph::visit::EdgeRef;
use rand::RngExt;

use super::config::{Def, Key, NODE_WRITE, REL_WRITE, Ty};
use super::kernels::{self, Simple, id_value};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, with_projection};
use super::sched::{Gate, Pace, Sched, rng};
use super::structure::sort_paced;
use super::traversal::{HighWater, list_row_bytes};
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
///
/// # Errors
///
/// The status check's error.
fn ungraph(s: &Simple, pace: &mut Pace<&Sched>) -> Result<UnGraph<(), ()>, Error> {
    let n = s.len();
    let mut g = UnGraph::with_capacity(n, s.entries() / 2);
    for _ in 0..n {
        g.add_node(());
    }
    for v in 0..n {
        pace.step(1)?;
        for w in s.of(v) {
            pace.step(1)?;
            if v < w {
                g.add_edge(NodeIndex::new(v), NodeIndex::new(w), ());
            }
        }
    }
    Ok(g)
}

/// petgraph's `greedy_matching_inner` (module documentation): the mate of
/// each node, `n` for none, with a last entry for the dummy node `n`.
/// `pace` stopping leaves it unfinished.
fn greedy_mates<G: Gate>(g: &UnGraph<(), ()>, pace: &mut Pace<G>) -> Vec<usize> {
    let n = g.node_count();
    let mut mate = vec![n; n + 1];
    let mut visited = vec![false; n];
    for start in 0..n {
        // A path of unvisited nodes from `start`, never backtracking, whose
        // edges are matched and unmatched in turn.
        let mut last = Some(start);
        let mut v = start;
        while !visited[v] {
            visited[v] = true;
            let next = g
                .neighbors(NodeIndex::new(v))
                .take_while(|_| pace.go(1))
                .map(NodeIndex::index)
                .find(|w| !visited[*w]);
            let Some(w) = next else {
                break;
            };
            if let Some(u) = last.take() {
                mate[u] = w;
                mate[w] = u;
            } else {
                last = Some(w);
            }
            v = w;
        }
        if !pace.go(1) {
            break;
        }
    }
    mate
}

/// petgraph's `Label` of a node in a search of Gabow's algorithm.
#[derive(Clone, Copy)]
enum Label {
    None,
    Start,
    /// An outer node whose path to the start goes through this outer node.
    Vertex(usize),
    /// An outer node of a blossom, closed by this edge between two outer
    /// nodes.
    Edge([usize; 2]),
    /// An inner node seen by the current search for a join, by edge index.
    Flag(usize),
}

impl Label {
    fn is_outer(self) -> bool {
        !matches!(self, Label::None | Label::Flag(_))
    }

    /// The outer node of [`Label::Vertex`].
    fn vertex(self) -> usize {
        match self {
            Label::Vertex(v) => v,
            _ => unreachable!("the mate of an inner node on a path has a vertex label"),
        }
    }
}

/// petgraph's `maximum_matching` (module documentation): the mate of each
/// node, `n` for none, with a last entry for the dummy node `n`; with
/// `greedy`, `greedy_matching`'s. `pace` stopping leaves it unfinished.
pub(crate) fn mates<G: Gate>(g: &UnGraph<(), ()>, greedy: bool, pace: &mut Pace<G>) -> Vec<usize> {
    let n = g.node_count();
    // A good initial matching.
    let mut mate = greedy_mates(g, pace);
    if greedy {
        return mate;
    }
    let mut label = vec![Label::None; n + 1];
    let mut first_inner = vec![usize::MAX; n + 1];
    let mut visited = vec![false; n];
    let mut queue = VecDeque::new();
    let mut paths = Vec::new();
    for start in 0..n {
        if mate[start] != n {
            continue;
        }
        // The labels and the visited flags are reset per search.
        if !pace.go(1 + n / 4) {
            return mate;
        }
        label[start] = Label::Start;
        first_inner[start] = n;
        visited.fill(false);
        queue.push_back(start);
        visited[start] = true;
        'search: while let Some(outer) = queue.pop_front() {
            for e in g.edges(NodeIndex::new(outer)) {
                if !pace.go(1) {
                    return mate;
                }
                let other = e.target().index();
                if outer == other {
                    continue;
                }
                if mate[other] == n && other != start {
                    // An augmenting path.
                    mate[other] = outer;
                    if !augment(outer, other, &mut mate, &label, &mut paths, pace) {
                        return mate;
                    }
                    break 'search;
                } else if label[other].is_outer() {
                    // An odd cycle: a blossom.
                    let on_label = |v: usize| {
                        if v != n && !visited[v] {
                            visited[v] = true;
                            queue.push_back(v);
                        }
                    };
                    if !find_join(
                        (e.id().index(), outer, other),
                        &mate,
                        &mut label,
                        &mut first_inner,
                        on_label,
                        pace,
                    ) {
                        return mate;
                    }
                } else {
                    let m = mate[other];
                    if !label[m].is_outer() {
                        label[m] = Label::Vertex(outer);
                        first_inner[m] = other;
                    }
                    if m != n && !visited[m] {
                        visited[m] = true;
                        queue.push_back(m);
                    }
                }
            }
        }
        label.fill(Label::None);
        queue.clear();
    }
    mate
}

/// petgraph's `find_join`: labels the inner nodes of the blossom that the
/// edge `(id, source, target)` closes and tells `on_label` each. `false`
/// when `pace` stopped.
fn find_join<G: Gate>(
    (id, source, target): (usize, usize, usize),
    mate: &[usize],
    label: &mut [Label],
    first_inner: &mut [usize],
    mut on_label: impl FnMut(usize),
    pace: &mut Pace<G>,
) -> bool {
    let dummy = mate.len() - 1;
    let mut left = first_inner[source];
    let mut right = first_inner[target];
    if left == right {
        // Both paths already meet there.
        return true;
    }
    label[left] = Label::Flag(id);
    label[right] = Label::Flag(id);
    // The two paths are walked in turn until one meets the other's flags.
    let join = loop {
        if !pace.go(1) {
            return false;
        }
        if right != dummy {
            std::mem::swap(&mut left, &mut right);
        }
        left = first_inner[label[mate[left]].vertex()];
        if matches!(label[left], Label::Flag(f) if f == id) {
            break left;
        }
        label[left] = Label::Flag(id);
    };
    for endpoint in [source, target] {
        let mut inner = first_inner[endpoint];
        while inner != join {
            if !pace.go(1) {
                return false;
            }
            on_label(inner);
            label[inner] = Label::Edge([source, target]);
            first_inner[inner] = join;
            inner = first_inner[label[mate[inner]].vertex()];
        }
    }
    if !pace.go(dummy) {
        return false;
    }
    for v in 0..dummy {
        if label[v].is_outer() && label[first_inner[v]].is_outer() {
            first_inner[v] = join;
        }
    }
    true
}

/// petgraph's `augment_path`: rematches the path from `outer`, whose new
/// mate is `other`, back to the start of the search. `paths` is scratch.
/// `false` when `pace` stopped.
fn augment<G: Gate>(
    outer: usize,
    other: usize,
    mate: &mut [usize],
    label: &[Label],
    paths: &mut Vec<(usize, usize)>,
    pace: &mut Pace<G>,
) -> bool {
    paths.clear();
    paths.push((outer, other));
    while let Some((outer, other)) = paths.pop() {
        if !pace.go(1) {
            return false;
        }
        let was = mate[outer];
        mate[outer] = other;
        // Otherwise the path is rematched to its end.
        if mate[was] == outer {
            match label[outer] {
                Label::Vertex(v) => {
                    mate[was] = v;
                    paths.push((v, was));
                }
                // Both ways round the blossom, the first one first.
                Label::Edge([source, target]) => {
                    paths.push((target, source));
                    paths.push((source, target));
                }
                _ => unreachable!("an outer node on an augmenting path"),
            }
        }
    }
    true
}

fn run_maximum_matching(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => maximum_matching(p, r))
}

fn maximum_matching<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    // Per node: the graph's 8 bytes, a label (24), three indexes, two
    // flags, and the growth of the queue and of the paths to rematch.
    r.mem.grow((n + 1) * 128 + s.entries() * 48)?;
    let mut pace = Pace::new(r.sched);
    let g = ungraph(&s, &mut pace)?;
    trace!(
        "graph",
        "{:?}",
        g.edge_references()
            .map(|e| (e.source().index(), e.target().index()))
            .collect::<Vec<_>>()
    );
    let m = mates(&g, r.cfg.bool("greedy"), &mut pace);
    r.sched.status()?;
    trace!(
        "mate",
        "{:?}",
        m[..n]
            .iter()
            .map(|w| Some(*w).filter(|w| *w != n))
            .collect::<Vec<_>>()
    );
    let mut rows = OutRows::new();
    for (v, &w) in m[..n].iter().enumerate() {
        if v < w && w < n {
            r.emit(&mut rows, vec![id_value(p, v), id_value(p, w)])?;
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
///
/// # Errors
///
/// The status check's error.
fn bipartite_matching_size(
    s: &Simple,
    looped: bool,
    pace: &mut Pace<&Sched>,
) -> Result<usize, Error> {
    const NONE: usize = usize::MAX;
    let n = s.len();
    if looped {
        return Ok(0);
    }
    let mut color = vec![NONE; n];
    let mut queue = VecDeque::with_capacity(n);
    for start in 0..n {
        if color[start] != NONE {
            continue;
        }
        color[start] = 1;
        queue.push_back(start);
        while let Some(v) = queue.pop_front() {
            for w in s.of(v) {
                pace.step(1)?;
                if color[w] == color[v] {
                    return Ok(0);
                }
                if color[w] == NONE {
                    color[w] = 1 - color[v];
                    queue.push_back(w);
                }
            }
        }
    }
    drop(queue);
    trace!("colour", "{color:?}");
    // Kuhn's augmenting paths from each node of colour 0.
    let mut matched = vec![NONE; n];
    let mut size = 0;
    let mut visited = vec![false; n];
    // (left node, next neighbour position); `via[i]` the right node through
    // which the left node after the `i`-th of `stack` was reached. A search
    // reaches each left node once.
    let mut stack: Vec<(usize, usize)> = Vec::with_capacity(n);
    let mut via: Vec<usize> = Vec::with_capacity(n);
    for u in (0..n).filter(|v| color[*v] == 0) {
        // A byte per node is cleared per search.
        pace.step(1 + n / 32)?;
        visited.fill(false);
        visited[u] = true;
        stack.clear();
        stack.push((u, 0));
        via.clear();
        let mut found = None;
        while let Some(&mut (x, ref mut next)) = stack.last_mut() {
            pace.step(1)?;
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
    Ok(size)
}

fn bipartite_matching<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    // `color`, `matched`, `via`, two words of `stack` (or the queue before
    // it) and `visited`.
    r.mem.grow(n * 6 * size_of::<usize>())?;
    let looped = (0..n).any(|v| p.out(v).any(|(w, _)| w.index() == v));
    let size = bipartite_matching_size(&s, looped, &mut Pace::new(r.sched))?;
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

/// The largest degree of the simple undirected graph `s`, and the most
/// entries that the nested candidate lists of a clique search from one node
/// hold together (rmp #416). A node `u` is in the lists of a search from `v`
/// only below neighbours of both, one level each: in at most
/// `min(degree(u), degree(v))` of them.
///
/// # Errors
///
/// As [`Mem::vec`]; the status check's error; a read error of `s`.
pub(super) fn nested_lists(s: &Simple, r: &mut Run<'_, '_>) -> Result<(usize, usize), Error> {
    let mut pace = Pace::new(r.sched);
    let mut degree = r.mem.vec(s.len(), 0usize)?;
    for (v, d) in degree.iter_mut().enumerate() {
        pace.step(1)?;
        *d = s.of(v).len();
    }
    let (mut widest, mut entries) = (0, 0);
    for (v, d) in degree.iter().enumerate() {
        let mut sum = 0;
        for u in s.of(v) {
            pace.step(1)?;
            sum += degree[u].min(*d);
        }
        widest = widest.max(*d);
        entries = entries.max(sum);
    }
    s.check()?;
    Ok((widest, entries))
}

/// petgraph's Bron-Kerbosch with a pivot (module documentation): calls
/// `found` with each maximal clique, ascending. `x` has room for the nodes
/// of `p`, and every list below is allocated at its bound, so that the
/// levels hold what [`maximal_cliques`] reserves.
fn bron_kerbosch(
    s: &Simple,
    clique: &mut Vec<usize>,
    mut p: Vec<usize>,
    mut x: Vec<usize>,
    pace: &mut Pace<&Sched>,
    found: &mut dyn FnMut(&[usize]) -> Result<(), Error>,
) -> Result<(), Error> {
    // The scans for the pivot and for the nodes to try.
    pace.step(1 + 2 * p.len())?;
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
    let mut todo: Vec<usize> = Vec::with_capacity(p.len());
    todo.extend(p.iter().filter(|v| **v == u || !s.adjacent(u, **v)));
    while let Some(v) = todo.pop() {
        pace.step(1 + 2 * p.len() + x.len())?;
        p.retain(|w| *w != v);
        let nv = s.of(v);
        let mut next_p = Vec::with_capacity(p.len().min(nv.len()));
        next_p.extend(p.iter().filter(|w| nv.contains(**w)));
        let mut next_x = Vec::with_capacity((p.len() + x.len()).min(nv.len()));
        next_x.extend(x.iter().filter(|w| nv.contains(**w)));
        clique.push(v);
        bron_kerbosch(s, clique, next_p, next_x, pace, found)?;
        clique.pop();
        let at = x.partition_point(|w| *w < v);
        x.insert(at, v);
    }
    Ok(())
}

fn maximal_cliques<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let n = p.node_count();
    // The search state, in words: the three lists of the first level, of `n`
    // nodes each; those of the levels below, each allocated for at most the
    // nodes of the level above that neighbour the node taken; the clique and
    // its sorted copy.
    let (widest, entries) = nested_lists(&s, r)?;
    let words = entries
        .saturating_add(n)
        .saturating_mul(3)
        .saturating_add(4 * (widest + 1));
    r.mem.grow(words.saturating_mul(size_of::<usize>()))?;
    let mut held = HighWater::default();
    let mut rows = OutRows::new();
    let mut count = 0i64;
    let mut clique = Vec::with_capacity(widest + 1);
    // NetworkX's `find_cliques` yields no clique for the empty graph
    // (`clique.py:250-251`); petgraph's search would return the empty one.
    if n > 0 {
        let rows = &mut rows;
        let count = &mut count;
        let mut pace = Pace::new(r.sched);
        let r = &mut *r;
        bron_kerbosch(
            &s,
            &mut clique,
            (0..n).collect(),
            Vec::with_capacity(n),
            &mut pace,
            &mut |c: &[usize]| {
                held.fit(r.mem, list_row_bytes(c.len()))?;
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
/// clique of `size` nodes whose common neighbours are `lists[from..]`, by
/// nodes of increasing index. The candidates of the levels below lie after
/// them, in the same list, which is left as it was. `false` when `pace`
/// stopped.
pub(super) fn extend_cliques<G: Gate>(
    s: &Simple,
    lists: &mut Vec<usize>,
    from: usize,
    size: usize,
    counts: &mut Vec<u64>,
    pace: &mut Pace<G>,
) -> bool {
    let to = lists.len();
    for i in from..to {
        if !pace.go(to - i) {
            return false;
        }
        let k = size + 1;
        if k >= 2 {
            if counts.len() < k - 1 {
                counts.resize(k - 1, 0);
            }
            counts[k - 2] += 1;
        }
        let nc = s.of(lists[i]);
        for j in i + 1..to {
            let w = lists[j];
            if nc.contains(w) {
                lists.push(w);
            }
        }
        if lists.len() > to && !extend_cliques(s, lists, to, k, counts, pace) {
            return false;
        }
        lists.truncate(to);
    }
    true
}

fn clique_counting<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let s = kernels::simple(p, r.mem)?;
    let (widest, entries) = nested_lists(&s, r)?;
    // A clique of `c` nodes takes `c (c - 1)` entries of the graph, and its
    // nodes have the degree `c - 1`: no node has more counts than this.
    let longest = widest.min(s.entries().isqrt());
    // Shared: the counts over all nodes. Per worker: the candidate lists, a
    // node's counts, their sums over the block, and a row.
    let sched = r.sched;
    sched.reduce_workers(
        r.mem,
        longest * size_of::<u64>(),
        entries
            .saturating_mul(size_of::<usize>())
            .saturating_add(2 * longest * size_of::<u64>())
            .saturating_add(list_row_bytes(longest)),
    )?;
    let ints = |c: &[u64]| {
        Value::List(
            c.iter()
                .map(|x| Value::Int(i64::try_from(*x).unwrap_or(i64::MAX)))
                .collect::<Vec<_>>()
                .into(),
        )
    };
    let add = |to: &mut Vec<u64>, c: &[u64]| {
        if to.len() < c.len() {
            to.resize(c.len(), 0);
        }
        for (g, x) in to.iter_mut().zip(c) {
            *g += x;
        }
    };
    let global: Mutex<Vec<u64>> = Mutex::new(Vec::with_capacity(longest));
    let mut rows = OutRows::new();
    sched.map_spooled(r.mem, &mut rows, |_, range, out| {
        let mut pace = Pace::new(sched);
        let mut lists = Vec::with_capacity(entries);
        // Cliques of `k − 1` nodes among the neighbours: `k − 1 ≥ 2`.
        let mut counts = Vec::with_capacity(longest);
        let mut sums = Vec::with_capacity(longest);
        for v in range {
            lists.clear();
            lists.extend(s.of(v));
            counts.clear();
            if !extend_cliques(&s, &mut lists, 0, 0, &mut counts, &mut pace) {
                return Ok(());
            }
            trace!("cq", "{v} {counts:?}");
            add(&mut sums, &counts);
            out.emit(&[id_value(p, v), ints(&counts)])?;
        }
        add(
            &mut global.lock().unwrap_or_else(PoisonError::into_inner),
            &sums,
        );
        Ok(())
    })?;
    s.check()?;
    let mut global = global.into_inner().unwrap_or_else(PoisonError::into_inner);
    for (i, g) in global.iter_mut().enumerate() {
        *g /= (i + 3) as u64;
    }
    Ok(Output::Rows {
        rows,
        extra: vec![("globalCount", ints(&global))],
    })
}

/// The greedy colouring of `s` in `order`.
///
/// # Errors
///
/// The status check's error.
fn greedy_colors(
    s: &Simple,
    order: &[usize],
    pace: &mut Pace<&Sched>,
) -> Result<Vec<usize>, Error> {
    const NONE: usize = usize::MAX;
    let mut colors = vec![NONE; s.len()];
    let mut used: Vec<bool> = Vec::new();
    for v in order {
        used.clear();
        used.resize(s.of(*v).len() + 1, false);
        pace.step(1)?;
        for w in s.of(*v) {
            pace.step(1)?;
            if colors[w] < used.len() {
                used[colors[w]] = true;
            }
        }
        colors[*v] = used.iter().position(|u| !u).unwrap_or(used.len());
        trace!("colour", "{v} {}", colors[*v]);
    }
    Ok(colors)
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

    /// The copy of `s`, read once.
    ///
    /// # Errors
    ///
    /// The status check's error.
    fn build(s: &Simple, pace: &mut Pace<&Sched>) -> Result<Compact, Error> {
        let n = s.len();
        let mut c = Compact {
            beg: Vec::with_capacity(n),
            end: Vec::with_capacity(n),
            adj: Vec::with_capacity(s.entries()),
        };
        for v in 0..n {
            c.beg.push(c.adj.len());
            // The indexes are below `n`, which fits `u32` ([`Self::bytes`]).
            c.adj.extend(s.of(v).iter().map(|w| w as u32));
            c.end.push(c.adj.len());
            pace.step(1 + c.end[v] - c.beg[v])?;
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
    pace: &mut Pace<&Sched>,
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
            pace.step(1)?;
            left[v] = true;
            count[v] = rest_deg[v];
            queue.insert((count[v], v));
        }
        while let Some((_, v)) = queue.pop_first() {
            pace.step(1)?;
            set.push(v);
            left[v] = false;
            // Every neighbour of `v` still in `left` leaves it; each
            // lowers its own neighbours' counts (`v`'s neighbours, which
            // all leave, included: harmless).
            for w in rows.row(v) {
                pace.step(1)?;
                if !left[w] {
                    continue;
                }
                left[w] = false;
                queue.remove(&(count[w], w));
                for y in rows.row(w) {
                    pace.step(1)?;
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
                pace.step(1)?;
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
/// `Ok(None)` for an unknown name. `pace` runs the statement's status
/// check, by the nodes and the adjacency entries read (rmp #223, #417). `independent_set` reads
/// the rows of `compact` when given (rmp #235), else those of `s`.
///
/// # Errors
///
/// The status check's error (25N14).
fn strategy_order(
    s: &Simple,
    compact: Option<Compact>,
    name: &str,
    seed: u64,
    pace: &mut Pace<&Sched>,
) -> Result<Option<Vec<usize>>, Error> {
    let n = s.len();
    let degree = |v: usize| s.of(v).len();
    Ok(Some(match name {
        "largest_first" => {
            let deg: Vec<usize> = (0..n).map(degree).collect();
            let mut o: Vec<usize> = (0..n).collect();
            if !sort_paced(&mut o, pace, |a, b| deg[*b].cmp(&deg[*a]).then(a.cmp(b))) {
                pace.step(0)?;
            }
            o
        }
        "random_sequential" => {
            let mut o: Vec<usize> = (0..n).collect();
            let mut g = rng(seed, 0);
            for i in (1..n).rev() {
                pace.step(1)?;
                o.swap(i, g.random_range(0..=i));
            }
            o
        }
        "smallest_last" => {
            let mut deg: Vec<usize> = (0..n).map(degree).collect();
            let mut buckets: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
            for (v, d) in deg.iter().enumerate() {
                pace.step(1)?;
                buckets.entry(*d).or_default().insert(v);
            }
            let mut removed = vec![false; n];
            let mut out = VecDeque::new();
            for _ in 0..n {
                pace.step(1)?;
                let (&d, set) = buckets.iter_mut().next().expect("a node");
                let u = set.pop_first().expect("a node");
                if set.is_empty() {
                    buckets.remove(&d);
                }
                out.push_front(u);
                removed[u] = true;
                for w in s.of(u) {
                    pace.step(1)?;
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
            Some(mut c) => independent_set_order(&mut c, degree, n, pace)?,
            None => {
                let mut rows = s;
                independent_set_order(&mut rows, degree, n, pace)?
            }
        },
        "connected_sequential_bfs" | "connected_sequential" | "connected_sequential_dfs" => {
            let dfs = name == "connected_sequential_dfs";
            let mut seen = vec![false; n];
            let mut out = Vec::with_capacity(n);
            for source in 0..n {
                pace.step(1)?;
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
                        pace.step(1)?;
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
                            pace.step(1)?;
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
                pace.step(1)?;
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
                    pace.step(1)?;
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
    let mut pace = Pace::new(r.sched);
    if strategy == "independent_set"
        && !disk_rows_forced()
        && let Some(bytes) = Compact::bytes(&s)
        && r.mem.fits(bytes)
    {
        r.mem.grow(bytes)?;
        compact = Some(Compact::build(&s, &mut pace)?);
    }
    #[cfg(test)]
    if strategy == "independent_set" {
        ROWS_IN_MEMORY.store(
            1 + u8::from(compact.is_some()),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let order =
        strategy_order(&s, compact, &strategy, r.cfg.seed(), &mut pace)?.ok_or_else(|| {
            invalid(
                "the parameter strategy must be one of largest_first, random_sequential, \
                 smallest_last, independent_set, connected_sequential_bfs, \
                 connected_sequential_dfs, connected_sequential, saturation_largest_first, DSATUR",
            )
        })?;
    trace!("order", "{order:?}");
    let colors = greedy_colors(&s, &order, &mut pace)?;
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
/// As [`Mem::grow`]; the status check's error.
fn dsatur_coloring<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    pace: &mut Pace<&Sched>,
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
        pace.step(1 + adj[v].len())?;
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
            pace.step(1)?;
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
    let (colored, count) = dsatur_coloring(p, r.mem, &mut Pace::new(r.sched))?;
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
fn jones_plassmann(s: &Simple, r: &mut Run<'_, '_>) -> Result<(Vec<usize>, usize), Error> {
    const NONE: usize = usize::MAX;
    let n = s.len();
    let first = |a: usize, b: usize| {
        let (da, db) = (s.of(a).len(), s.of(b).len());
        da > db || (da == db && a < b)
    };
    let mut colors = r.mem.vec(n, NONE)?;
    let mut next = r.mem.vec(n, NONE)?;
    // Per worker: the flags of the colours around a node.
    let widest = (0..n).map(|v| s.of(v).len()).max().unwrap_or(0);
    r.sched.reduce_workers(r.mem, 0, widest + 1)?;
    let mut rounds = 0;
    let mut left = n;
    while left > 0 {
        rounds += 1;
        let prev = &colors;
        let done = r.sched.fill(&mut next, |_, range, out| {
            let mut done = 0usize;
            let mut used: Vec<bool> = Vec::with_capacity(widest + 1);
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
    // The nodes of each colour.
    let mut size = r
        .mem
        .vec(colors.iter().max().map_or(0, |c| c + 1), 0usize)?;
    let mut pace = Pace::new(r.sched);
    for c in &colors {
        pace.step(1)?;
        size[*c] += 1;
    }
    let min = match r.cfg.get("minCommunitySize") {
        Value::Int(m) => usize::try_from(*m).unwrap_or(0),
        _ => 0,
    };
    let mut rows = OutRows::new();
    for (v, c) in colors.iter().enumerate() {
        if size[*c] >= min {
            r.emit(&mut rows, vec![id_value(p, v), Value::Int(*c as i64)])?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("nodeCount", Value::Int(n as i64)),
            (
                "colorCount",
                Value::Int(size.iter().filter(|x| **x > 0).count() as i64),
            ),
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
    let mut pace = Pace::new(r.sched);
    let mut edges: Vec<(usize, usize)> = Vec::with_capacity(m);
    let mut slots: Vec<usize> = Vec::with_capacity(m);
    for u in 0..n {
        pace.step(1)?;
        for (v, slot) in p.out(u) {
            pace.step(1)?;
            edges.push((u, v.index()));
            slots.push(slot);
        }
    }
    trace!("graph", "{edges:?}");
    let seq = feedback_sequence(n, &edges, &mut pace);
    r.sched.status()?;
    let mut rows = OutRows::new();
    let arcs = edges
        .iter()
        .zip(&slots)
        .filter(|((u, v), _)| seq[*u] >= seq[*v]);
    trace!(
        "arcs",
        "{:?}",
        arcs.clone().map(|(e, _)| *e).collect::<Vec<_>>()
    );
    for (&(u, v), &slot) in arcs {
        pace.step(1)?;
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

/// The bucket of a node still in the graph, by its degrees.
#[derive(Clone, Copy)]
enum Bucket {
    Sinks,
    Sources,
    /// Out-degree minus in-degree, not negative.
    Positive(usize),
    /// In-degree minus out-degree, minus 1.
    Negative(usize),
}

/// petgraph's `Buckets` (module documentation): the nodes still in the
/// graph in doubly linked lists by [`Bucket`], as arrays by node.
struct Buckets {
    out_degree: Vec<usize>,
    in_degree: Vec<usize>,
    /// Whether the node is in a list, and its neighbours there, [`END`] for
    /// none.
    listed: Vec<bool>,
    prev: Vec<usize>,
    next: Vec<usize>,
    /// The first node of each list.
    sinks: usize,
    sources: usize,
    positive: Vec<usize>,
    negative: Vec<usize>,
}

/// No node: the end of a list.
const END: usize = usize::MAX;

impl Buckets {
    fn bucket(&self, v: usize) -> Bucket {
        let (o, i) = (self.out_degree[v], self.in_degree[v]);
        if o == 0 {
            Bucket::Sinks
        } else if i == 0 {
            Bucket::Sources
        } else if o >= i {
            Bucket::Positive(o - i)
        } else {
            Bucket::Negative(i - o - 1)
        }
    }

    fn head(&mut self, b: Bucket) -> &mut usize {
        let (list, k) = match b {
            Bucket::Sinks => return &mut self.sinks,
            Bucket::Sources => return &mut self.sources,
            Bucket::Positive(k) => (&mut self.positive, k),
            Bucket::Negative(k) => (&mut self.negative, k),
        };
        if list.len() <= k {
            list.resize(k + 1, END);
        }
        &mut list[k]
    }

    /// Puts `v` first in the list of its bucket.
    fn push_front(&mut self, v: usize) {
        let head = self.head(self.bucket(v));
        let first = std::mem::replace(head, v);
        if first != END {
            self.prev[first] = v;
        }
        self.prev[v] = END;
        self.next[v] = first;
        self.listed[v] = true;
    }

    /// Takes `v` out of the list of its bucket.
    fn remove(&mut self, v: usize) {
        let (prev, next) = (self.prev[v], self.next[v]);
        if prev == END {
            *self.head(self.bucket(v)) = next;
        } else {
            self.next[prev] = next;
        }
        if next != END {
            self.prev[next] = prev;
        }
        self.listed[v] = false;
    }

    /// Takes the edges of `v`, removed from the graph, off its neighbours.
    fn update_neighbours<G: Gate>(
        &mut self,
        v: usize,
        (targets, sources): (&[usize], &[usize]),
        pace: &mut Pace<G>,
    ) -> bool {
        for (list, incoming) in [(targets, true), (sources, false)] {
            for &w in list {
                if !pace.go(1) {
                    return false;
                }
                // `v` itself and the nodes removed before are in no list.
                if w == v || !self.listed[w] {
                    continue;
                }
                self.remove(w);
                if incoming {
                    self.in_degree[w] -= 1;
                } else {
                    self.out_degree[w] -= 1;
                }
                self.push_front(w);
            }
        }
        true
    }
}

/// The rows of `edges` by one end: the offsets of each node's row and the
/// other ends, in edge order; `None` when `pace` stopped.
fn rows_by<G: Gate>(
    n: usize,
    edges: &[(usize, usize)],
    ends: impl Fn(&(usize, usize)) -> (usize, usize),
    pace: &mut Pace<G>,
) -> Option<(Vec<usize>, Vec<usize>)> {
    let mut start = vec![0usize; n + 1];
    for e in edges {
        if !pace.go(1) {
            return None;
        }
        start[ends(e).0 + 1] += 1;
    }
    for v in 0..n {
        start[v + 1] += start[v];
    }
    let mut at = start.clone();
    let mut other = vec![0usize; edges.len()];
    for e in edges {
        if !pace.go(1) {
            return None;
        }
        let (v, w) = ends(e);
        other[at[v]] = w;
        at[v] += 1;
    }
    Some((start, other))
}

/// petgraph's `good_node_sequence` (module documentation): the position of
/// each node with an edge in Eades, Lin and Smyth's sequence. An edge is in
/// the feedback arc set when its source's position is not below its
/// target's. `pace` stopping leaves it unfinished.
pub(crate) fn feedback_sequence<G: Gate>(
    n: usize,
    edges: &[(usize, usize)],
    pace: &mut Pace<G>,
) -> Vec<usize> {
    let mut seq = vec![0usize; n];
    let Some((out_start, targets)) = rows_by(n, edges, |e| *e, pace) else {
        return seq;
    };
    let Some((in_start, sources)) = rows_by(n, edges, |e| (e.1, e.0), pace) else {
        return seq;
    };
    let row = |v: usize| {
        (
            &targets[out_start[v]..out_start[v + 1]],
            &sources[in_start[v]..in_start[v + 1]],
        )
    };
    let degrees = |start: &[usize]| start.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>();
    let mut b = Buckets {
        out_degree: degrees(&out_start),
        in_degree: degrees(&in_start),
        listed: vec![false; n],
        prev: vec![END; n],
        next: vec![END; n],
        sinks: END,
        sources: END,
        positive: Vec::new(),
        negative: Vec::new(),
    };
    // The nodes enter their lists in the order the edges first name them.
    for v in edges.iter().flat_map(|e| [e.0, e.1]) {
        if !pace.go(1) {
            return seq;
        }
        if !b.listed[v] {
            b.push_front(v);
        }
    }
    let mut first: Vec<usize> = Vec::with_capacity(n);
    // The second sequence, last node first.
    let mut second: Vec<usize> = Vec::with_capacity(n);
    loop {
        let mut moved = false;
        while b.sinks != END {
            let v = b.sinks;
            b.remove(v);
            if !b.update_neighbours(v, row(v), pace) {
                return seq;
            }
            second.push(v);
            moved = true;
        }
        while b.sources != END {
            let v = b.sources;
            b.remove(v);
            if !b.update_neighbours(v, row(v), pace) {
                return seq;
            }
            first.push(v);
            moved = true;
        }
        // One node of the largest out-degree minus in-degree, then the
        // sinks and sources again.
        while b.positive.last() == Some(&END) {
            b.positive.pop();
        }
        let next = match b.positive.last() {
            Some(v) => Some(*v),
            None => {
                let k = b.negative.iter().position(|v| *v != END);
                if !pace.go(k.unwrap_or(b.negative.len())) {
                    return seq;
                }
                k.map(|k| b.negative[k])
            }
        };
        if let Some(v) = next {
            b.remove(v);
            if !b.update_neighbours(v, row(v), pace) {
                return seq;
            }
            first.push(v);
            moved = true;
        }
        if !moved {
            break;
        }
    }
    for (i, v) in first
        .into_iter()
        .chain(second.into_iter().rev())
        .enumerate()
    {
        seq[v] = i;
    }
    seq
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
    let len = |v: &Value| match v {
        Value::List(l) => l.len(),
        _ => 0,
    };
    let (a, b) = (len(&r.args[0]), len(&r.args[1]));
    // The two lists, which double as they grow. Per pair, at most: an entry
    // of the map of sets with its share of a node (74 B), the smallest
    // allocation of a set of members (104 B), an entry in one and in
    // `uncovered` (22 B each), and the sets in order and taken, which double
    // (24 B each).
    r.mem.grow(
        a.saturating_add(b)
            .saturating_mul(24)
            .saturating_add(a.min(b).saturating_mul(272)),
    )?;
    let elements = ids(&r.args[0], "element_vertexes")?;
    let sets = ids(&r.args[1], "set_vertexes")?;
    let pairs = elements.len().min(sets.len());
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
/// `go_on` is asked by the memberships read ([`Pace`]) and ends the work
/// early with an unfinished result, which the caller then discards
/// ([`super::sched::Sched::go_on`], rmp #417).
pub(crate) fn greedy_cover(elements: &[u64], sets: &[u64], go_on: &dyn Fn() -> bool) -> Vec<u64> {
    let mut order: Vec<u64> = Vec::new();
    let mut members: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    let mut pace = Pace::new(go_on);
    for (e, s) in elements.iter().zip(sets) {
        if !pace.go(1) {
            return Vec::new();
        }
        if !members.contains_key(s) {
            order.push(*s);
        }
        members.entry(*s).or_default().insert(*e);
    }
    let mut uncovered: BTreeSet<u64> = elements.iter().copied().collect();
    let mut out = Vec::new();
    while !uncovered.is_empty() {
        let mut best: Option<(usize, u64)> = None;
        for s in &order {
            if !pace.go(1 + members[s].len()) {
                return Vec::new();
            }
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

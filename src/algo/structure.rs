//! The isomorphism and graph recognition family and the derived
//! structures family (rmp #69): ALG-189 graph isomorphism, ALG-190
//! subgraph isomorphism, ALG-194 bipartiteness, ALG-203 tournament tests,
//! ALG-204 degree-sequence realisability, ALG-205 transitive closure,
//! ALG-206 transitive reduction. All run on one worker.
//!
//! * **189, 190** run petgraph 0.8.3's VF2 (`is_isomorphic_matching`,
//!   `is_isomorphic_subgraph_matching`), copied here from
//!   `src/algo/isomorphism.rs` (MIT, licence text in
//!   [`super::projection`]) so that the search, exponential in the worst
//!   case, runs the status check ([`Pace`], rmp #417). Modified:
//!   specialised to the graphs below, whose nodes carry no weight; it
//!   answers whether a mapping exists and returns none. The graphs are
//!   petgraph `Graph`s built from the two projections (`nodeLabels`/`relationshipTypes` and
//!   `otherNodeLabels`/`otherRelationshipTypes`): petgraph's VF2 expects
//!   no parallel edges (`isomorphism.rs:793`), so each node pair holds one
//!   edge weighted by its number of parallel edges, and edges match when
//!   their counts are equal (`algorithm-entries.md` Signatures). The
//!   projection's own wrapper lacks `GetAdjacencyMatrix`, which VF2 needs.
//!   190 asks whether the second projection is isomorphic to a
//!   node-induced subgraph of the first (`isomorphism.rs:870-894`).
//! * **194** copies rustworkx-core @ `25398ab47f66`
//!   `rustworkx-core/src/coloring.rs` (`two_color`; Apache-2.0, see
//!   `LICENSE-APACHE`; the rustworkx contributors, no copyright line in
//!   the file): each component from its first node, colour 1, a stack,
//!   neighbours over both directions, a conflict ends the run. Modified:
//!   dense arrays instead of a map; the colour is the side.
//! * **203, 204** copy graphalgs @ `1f8a412ef4af` `src/tournament.rs`
//!   (`is_tournament`, `is_tournament_transitive`) and `src/spec/mod.rs`
//!   (`is_degree_sequence_graphlike`; MIT, "Copyright (c) 2021
//!   PrototypeRailGun", licence text in [`super::paths`]). Modified: the
//!   empty graph is a tournament (graphalgs computes `n − 1` and
//!   underflows; NetworkX's `is_tournament` holds it true); `transitive`
//!   is reported only for a tournament, false otherwise.
//! * **205, 206** copy petgraph 0.8.3's
//!   `dag_transitive_reduction_closure` and
//!   `dag_to_toposorted_adjacency_list` (`src/algo/tred.rs`, MIT, licence
//!   text in [`super::projection`]). Modified (rmp #417): the status check
//!   runs inside; the rows of the closure lie in one array whose growth is
//!   reserved, and the successors of a node are read from the projection
//!   when its row is built, instead of two adjacency lists; parallel edges
//!   count once: petgraph's closure adds a parallel edge's target twice.
//!   The order is Kahn's levels ([`super::kernels::levels`]); a node in no
//!   level lies on or after a cycle, and the run fails with 22N11
//!   (`algorithm-entries.md`). 206's kept edge of a pair is its first in
//!   forward order.
//!
//! The file also holds the family's shared means of stopping: [`Pace`],
//! which runs the status check every [`PACE`] units of work of a loop, and
//! [`sort_paced`], a sort that does so.

use std::cmp::Ordering;

use petgraph::graph::{Graph, NodeIndex};
use petgraph::visit::GetAdjacencyMatrix;
use petgraph::{Directed, Direction, EdgeType, Undirected};

use super::config::{Def, Key, NODE_WRITE, REL_WRITE, Ty};
use super::derived::Derived;
use super::kernels::{self, id_value};
use super::projection::{DiskProjection, Ix, Orientation, RunCsr, with_projection};
use super::sched::Sched;
use super::{EDGE_PROP_WRITE_COLUMNS, Entry, OutRows, Output, REL_WRITE_COLUMNS, Run, WriteKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::array::Equal;
use crate::types::Value;

/// The work between two status checks of a [`Pace`], in units of one node,
/// edge or array element visited. PERF: a unit costs from about a
/// nanosecond (an array element) to a block read (an edge of a list that
/// is not cached), so a check comes at worst after this many reads, and
/// its two clock reads (TS-20) are spread over all of them.
pub(crate) const PACE: usize = 8192;

/// A status check that answers whether the statement may go on.
pub(crate) trait Gate {
    /// Runs the check.
    fn go_on(&self) -> bool;
}

impl Gate for &Sched {
    fn go_on(&self) -> bool {
        Sched::go_on(self)
    }
}

impl Gate for &dyn Fn() -> bool {
    fn go_on(&self) -> bool {
        self()
    }
}

/// Runs a status check once per [`PACE`] units of work (rmp #417): for the
/// loops of a block or of a serial kernel, whose length depends on the
/// graph or the configuration.
pub(crate) struct Pace<G> {
    gate: G,
    left: usize,
    stopped: bool,
}

impl<G: Gate> Pace<G> {
    pub(crate) fn new(gate: G) -> Pace<G> {
        Pace {
            gate,
            left: PACE,
            stopped: false,
        }
    }

    /// Accounts for `work` units, and runs the check when they are due.
    /// At `false`, and at every later call, the caller leaves its loops
    /// with whatever it holds; whoever runs it then fails with the check's
    /// error ([`Sched::status`], or the end of the call that runs the
    /// blocks) and uses no result.
    #[inline]
    pub(crate) fn go(&mut self, work: usize) -> bool {
        if work < self.left {
            self.left -= work;
            return true;
        }
        self.due()
    }

    #[cold]
    fn due(&mut self) -> bool {
        if !self.stopped && self.gate.go_on() {
            self.left = PACE;
            return true;
        }
        self.stopped = true;
        self.left = 0;
        false
    }
}

impl Pace<&Sched> {
    /// As [`Pace::go`], for a serial loop that can fail.
    ///
    /// # Errors
    ///
    /// The status check's error.
    #[inline]
    pub(crate) fn step(&mut self, work: usize) -> Result<(), Error> {
        if self.go(work) {
            Ok(())
        } else {
            self.gate.status()
        }
    }
}

/// The longest run [`sort_paced`] sorts between two checks.
const SORT_RUN: usize = 4096;

/// Sorts `v` stably by `cmp` as `slice::sort_by` does, with `pace`
/// (rmp #417): sorted runs of [`SORT_RUN`] elements, merged pairwise
/// bottom up through a second array of `v`'s length, which the caller
/// reserves. At `false` the statement stops and `v` holds no usable order.
pub(crate) fn sort_paced<T: Copy, G: Gate>(
    v: &mut Vec<T>,
    pace: &mut Pace<G>,
    cmp: impl Fn(&T, &T) -> Ordering,
) -> bool {
    for run in v.chunks_mut(SORT_RUN) {
        if !pace.go(SORT_RUN) {
            return false;
        }
        run.sort_by(&cmp);
    }
    if v.len() <= SORT_RUN {
        return true;
    }
    let mut buf: Vec<T> = Vec::with_capacity(v.len());
    let mut width = SORT_RUN;
    while width < v.len() {
        buf.clear();
        for pair in v.chunks(2 * width) {
            let (mut a, mut b) = pair.split_at(width.min(pair.len()));
            while let (Some(x), Some(y)) = (a.first(), b.first()) {
                if !pace.go(1) {
                    return false;
                }
                // The left run wins a tie: the sort is stable.
                if cmp(y, x) == Ordering::Less {
                    buf.push(*y);
                    b = &b[1..];
                } else {
                    buf.push(*x);
                    a = &a[1..];
                }
            }
            buf.extend_from_slice(a);
            buf.extend_from_slice(b);
        }
        std::mem::swap(v, &mut buf);
        width *= 2;
    }
    true
}

const ISO_KEYS: &[Key] = &[
    Key::new("otherNodeLabels", Ty::Names, Def::Required),
    Key::new("otherRelationshipTypes", Ty::Names, Def::Required),
];

/// ALG-189: `gds.isIsomorphic.stream`.
pub(crate) const IS_ISOMORPHIC: Entry = Entry {
    algs: &[189],
    stream: "gds.isIsomorphic.stream",
    keys: ISO_KEYS,
    stream_columns: &["isomorphic"],
    run: run_isomorphic,
    second: true,
    ..Entry::BASE
};

/// ALG-190: `gds.isIsomorphicSubgraph.stream`.
pub(crate) const IS_ISOMORPHIC_SUBGRAPH: Entry = Entry {
    algs: &[190],
    stream: "gds.isIsomorphicSubgraph.stream",
    keys: ISO_KEYS,
    stream_columns: &["isomorphic"],
    run: run_isomorphic_subgraph,
    second: true,
    ..Entry::BASE
};

/// ALG-194: `gds.isBipartiteUndirected.stream` and `.write`.
pub(crate) const BIPARTITE: Entry = Entry {
    algs: &[194],
    stream: "gds.isBipartiteUndirected.stream",
    write: Some("gds.isBipartiteUndirected.write"),
    undirected: true,
    stream_columns: &["nodeId", "side"],
    write_columns: &["bipartite", "nodePropertiesWritten", "configuration"],
    run: run_bipartite,
    write_keys: NODE_WRITE,
    write_kind: WriteKind::NodeProp { id: 0, value: 1 },
    ..Entry::BASE
};

/// ALG-203: `gds.isTournament.stream`.
pub(crate) const TOURNAMENT: Entry = Entry {
    algs: &[203],
    stream: "gds.isTournament.stream",
    stream_columns: &["tournament", "transitive"],
    run: run_tournament,
    ..Entry::BASE
};

/// ALG-204: `gds.isDegreeSequenceGraphlike.stream`.
pub(crate) const GRAPHLIKE: Entry = Entry {
    algs: &[204],
    stream: "gds.isDegreeSequenceGraphlike.stream",
    keys: &[Key::new("degreeSequence", Ty::Ints, Def::Required)],
    stream_columns: &["graphlike"],
    run: run_graphlike,
    ..Entry::BASE
};

/// ALG-205: `gds.transitiveClosure.stream` and `.write`.
pub(crate) const CLOSURE: Entry = Entry {
    algs: &[205],
    stream: "gds.transitiveClosure.stream",
    write: Some("gds.transitiveClosure.write"),
    stream_columns: &["sourceNode", "targetNode"],
    write_columns: REL_WRITE_COLUMNS,
    run: run_closure,
    write_keys: REL_WRITE,
    write_kind: WriteKind::Rels { src: 0, dst: 1 },
    ..Entry::BASE
};

/// ALG-206: `gds.transitiveReduction.stream` and `.write`.
pub(crate) const REDUCTION: Entry = Entry {
    algs: &[206],
    stream: "gds.transitiveReduction.stream",
    write: Some("gds.transitiveReduction.write"),
    stream_columns: &["sourceNode", "targetNode", "relationshipId"],
    write_columns: EDGE_PROP_WRITE_COLUMNS,
    run: run_reduction,
    write_kind: WriteKind::EdgeFlag { edge: 2 },
    ..Entry::BASE
};

fn one_row(r: &mut Run<'_, '_>, row: Vec<Value>) -> Result<Output, Error> {
    let mut rows = OutRows::new();
    r.emit(&mut rows, row)?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// The edges of a projection as one weighted edge per node pair, the
/// weight the number of parallel edges (module documentation), over the
/// stored direction; under `UNDIRECTED` each pair is unordered.
///
/// # Errors
///
/// The status check's error.
fn counted<I: Ix>(
    p: &DiskProjection<I>,
    pace: &mut Pace<&Sched>,
) -> Result<Vec<(usize, usize, u32)>, Error> {
    let undirected = p.orientation == Orientation::Undirected;
    let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(p.edge_count());
    for u in 0..p.node_count() {
        pace.step(1)?;
        for (v, _) in p.forward(u) {
            pace.step(1)?;
            let v = v.index();
            pairs.push(if undirected {
                (u.min(v), u.max(v))
            } else {
                (u, v)
            });
        }
    }
    if !sort_paced(&mut pairs, pace, Ord::cmp) {
        pace.step(0)?;
    }
    let distinct = pairs.chunk_by(|x, y| x == y).count();
    let mut out: Vec<(usize, usize, u32)> = Vec::with_capacity(distinct);
    for (a, b) in pairs {
        pace.step(1)?;
        match out.last_mut() {
            Some(last) if (last.0, last.1) == (a, b) => last.2 += 1,
            _ => out.push((a, b, 1)),
        }
    }
    Ok(out)
}

/// The answer of VF2 for the run's two projections; `subgraph` asks
/// whether the second is isomorphic to an induced subgraph of the first.
fn vf2(r: &mut Run<'_, '_>, subgraph: bool) -> Result<Output, Error> {
    let other = r.other.expect("a second projection");
    // Class C (design Q5 §5.6): the bound of both in-memory graphs, of the
    // search's state and stack, and of the pair lists `counted` sorts,
    // reserved before anything is read.
    let (na, ma) = with_projection!(r.graph, p => (p.node_count(), p.edge_count()));
    let (nb, mb) = with_projection!(other, p => (p.node_count(), p.edge_count()));
    r.mem.grow(
        (na + nb) * 128
            + (ma + mb) * (48 + 2 * size_of::<usize>())
            + (na.saturating_mul(na) + nb.saturating_mul(nb)) / 8
            + 64,
    )?;
    let sched = r.sched;
    let mut pace = Pace::new(sched);
    let (a, undirected) = with_projection!(r.graph, p => {
        (counted(p, &mut pace)?, p.orientation == Orientation::Undirected)
    });
    let b = with_projection!(other, p => counted(p, &mut pace)?);
    trace!("counted", "{undirected} {a:?} {b:?}");
    let iso = if undirected {
        vf2_of::<Undirected>((na, &a), (nb, &b), subgraph, &mut pace)?
    } else {
        vf2_of::<Directed>((na, &a), (nb, &b), subgraph, &mut pace)?
    };
    one_row(r, vec![Value::Bool(iso)])
}

/// The node count and the weighted edges of a graph VF2 reads.
type Counted<'a> = (usize, &'a [(usize, usize, u32)]);

fn vf2_of<Ty: EdgeType>(
    a: Counted<'_>,
    b: Counted<'_>,
    subgraph: bool,
    pace: &mut Pace<&Sched>,
) -> Result<bool, Error> {
    let ga = weighted_graph::<Ty>(a, pace)?;
    let gb = weighted_graph::<Ty>(b, pace)?;
    let found = if subgraph {
        is_isomorphic(&gb, &ga, true, pace)
    } else {
        is_isomorphic(&ga, &gb, false, pace)
    };
    // A stopped search answers nothing.
    pace.gate.status()?;
    Ok(found)
}

fn weighted_graph<Ty: EdgeType>(
    (n, edges): Counted<'_>,
    pace: &mut Pace<&Sched>,
) -> Result<Graph<(), u32, Ty>, Error> {
    let mut g = Graph::with_capacity(n, edges.len());
    for _ in 0..n {
        g.add_node(());
    }
    for (a, b, c) in edges {
        pace.step(1)?;
        g.add_edge(NodeIndex::new(*a), NodeIndex::new(*b), *c);
    }
    Ok(g)
}

/// No node is mapped to this one.
const UNMAPPED: usize = usize::MAX;

/// petgraph's `Vf2State` (module documentation): one graph's side of the
/// mapping under construction.
struct Vf2State<'a, Ty: EdgeType> {
    graph: &'a Graph<(), u32, Ty>,
    /// The node of the other graph each node is mapped to, or [`UNMAPPED`].
    mapping: Vec<usize>,
    /// Non-zero for a node mapped or with an edge from a mapped one: the
    /// number of mapped nodes when it became so.
    out: Vec<usize>,
    /// The same for edges into a mapped node; empty for an undirected
    /// graph, where it would equal `out`.
    ins: Vec<usize>,
    out_size: usize,
    ins_size: usize,
    matrix: <Graph<(), u32, Ty> as GetAdjacencyMatrix>::AdjMatrix,
    generation: usize,
}

/// The nodes a candidate pair is taken from.
#[derive(Copy, Clone)]
enum OpenList {
    Out,
    In,
    Other,
}

/// A step of the search; a pair holds a node of each graph.
#[derive(Copy, Clone)]
enum Frame {
    Outer,
    Inner((usize, usize), OpenList),
    Unwind((usize, usize), OpenList),
}

impl<'a, Ty: EdgeType> Vf2State<'a, Ty> {
    fn new(graph: &'a Graph<(), u32, Ty>) -> Self {
        let n = graph.node_count();
        Vf2State {
            graph,
            mapping: vec![UNMAPPED; n],
            out: vec![0; n],
            ins: vec![0; if graph.is_directed() { n } else { 0 }],
            out_size: 0,
            ins_size: 0,
            matrix: graph.adjacency_matrix(),
            generation: 0,
        }
    }

    fn neighbors(&self, v: usize, d: Direction) -> impl Iterator<Item = usize> + use<'a, Ty> {
        self.graph
            .neighbors_directed(NodeIndex::new(v), d)
            .map(NodeIndex::index)
    }

    fn is_adjacent(&self, a: usize, b: usize) -> bool {
        self.graph
            .is_adjacent(&self.matrix, NodeIndex::new(a), NodeIndex::new(b))
    }

    /// Maps `from` to `to`; returns the neighbours visited.
    fn push_mapping(&mut self, from: usize, to: usize) -> usize {
        self.generation += 1;
        self.mapping[from] = to;
        let mut work = 0;
        for w in self.neighbors(from, Direction::Outgoing) {
            work += 1;
            if self.out[w] == 0 {
                self.out[w] = self.generation;
                self.out_size += 1;
            }
        }
        if self.graph.is_directed() {
            for w in self.neighbors(from, Direction::Incoming) {
                work += 1;
                if self.ins[w] == 0 {
                    self.ins[w] = self.generation;
                    self.ins_size += 1;
                }
            }
        }
        work
    }

    /// Undoes the last [`Vf2State::push_mapping`]; returns the neighbours
    /// visited.
    fn pop_mapping(&mut self, from: usize) -> usize {
        self.mapping[from] = UNMAPPED;
        let mut work = 0;
        for w in self.neighbors(from, Direction::Outgoing) {
            work += 1;
            if self.out[w] == self.generation {
                self.out[w] = 0;
                self.out_size -= 1;
            }
        }
        if self.graph.is_directed() {
            for w in self.neighbors(from, Direction::Incoming) {
                work += 1;
                if self.ins[w] == self.generation {
                    self.ins[w] = 0;
                    self.ins_size -= 1;
                }
            }
        }
        self.generation -= 1;
        work
    }

    /// The first unmapped node of `list` from `from` on.
    fn next<G: Gate>(&self, list: OpenList, from: usize, pace: &mut Pace<G>) -> Option<usize> {
        let marks = match list {
            OpenList::Out => &self.out,
            // Empty for an undirected graph.
            OpenList::In => &self.ins,
            OpenList::Other => &self.mapping,
        };
        let found = (from..marks.len()).find(|&v| {
            self.mapping[v] == UNMAPPED && (matches!(list, OpenList::Other) || marks[v] > 0)
        });
        // A stop is seen by the search's own next call.
        let _ = pace.go(found.unwrap_or(marks.len()).saturating_sub(from));
        found
    }

    /// The node of the other graph that `w`, a neighbour of `v`, is mapped
    /// to when `v` is mapped to `other`.
    fn image(&self, v: usize, w: usize, other: usize) -> usize {
        if w == v { other } else { self.mapping[w] }
    }

    fn weight<G: Gate>(&self, a: usize, b: usize, pace: &mut Pace<G>) -> Option<u32> {
        self.graph
            .edges(NodeIndex::new(a))
            .take_while(|_| pace.go(1))
            .find(|e| petgraph::visit::EdgeRef::target(e).index() == b)
            .map(|e| *e.weight())
    }

    /// The number of edges of `v` in direction `d`, or `None` when one to
    /// or from a mapped node has no counterpart at `other_v` in `other`.
    fn matched<G: Gate>(
        &self,
        other: &Self,
        v: usize,
        other_v: usize,
        d: Direction,
        pace: &mut Pace<G>,
    ) -> Option<usize> {
        let mut count = 0;
        for w in self.neighbors(v, d) {
            if !pace.go(1) {
                return None;
            }
            count += 1;
            let image = match d {
                Direction::Outgoing => self.image(v, w, other_v),
                // A self-loop is handled with the outgoing edges.
                Direction::Incoming => self.mapping[w],
            };
            let adjacent = match d {
                _ if image == UNMAPPED => true,
                Direction::Outgoing => other.is_adjacent(other_v, image),
                Direction::Incoming => other.is_adjacent(image, other_v),
            };
            if !adjacent {
                return None;
            }
        }
        Some(count)
    }

    /// Whether every edge between `v` and a mapped node weighs as much as
    /// its counterpart at `other_v` in `other`.
    fn same_weights<G: Gate>(
        &self,
        other: &Self,
        v: usize,
        other_v: usize,
        pace: &mut Pace<G>,
    ) -> bool {
        for w in self.neighbors(v, Direction::Outgoing) {
            let image = self.image(v, w, other_v);
            if image != UNMAPPED {
                let mine = self.weight(v, w, pace);
                if mine.is_none() || mine != other.weight(other_v, image, pace) {
                    return false;
                }
            }
        }
        if self.graph.is_directed() {
            for w in self.neighbors(v, Direction::Incoming) {
                // A self-loop is handled with the outgoing edges.
                let image = self.mapping[w];
                if image != UNMAPPED {
                    let mine = self.weight(w, v, pace);
                    if mine.is_none() || mine != other.weight(image, other_v, pace) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// petgraph's `is_feasible`: whether mapping `v0` to `v1` keeps every edge
/// to the nodes mapped so far.
fn is_feasible<Ty: EdgeType, G: Gate>(
    st0: &Vf2State<'_, Ty>,
    st1: &Vf2State<'_, Ty>,
    (v0, v1): (usize, usize),
    pace: &mut Pace<G>,
) -> bool {
    let mut degrees_fit = |d| {
        let Some(k0) = st0.matched(st1, v0, v1, d, pace) else {
            return false;
        };
        st1.matched(st0, v1, v0, d, pace).is_some_and(|k1| k0 <= k1)
    };
    degrees_fit(Direction::Outgoing)
        && (!st0.graph.is_directed() || degrees_fit(Direction::Incoming))
        && st0.same_weights(st1, v0, v1, pace)
        && st1.same_weights(st0, v1, v0, pace)
}

/// petgraph's `next_candidate`: the first pair of the first list that
/// both graphs have unmapped nodes in.
fn next_candidate<Ty: EdgeType, G: Gate>(
    st0: &Vf2State<'_, Ty>,
    st1: &Vf2State<'_, Ty>,
    pace: &mut Pace<G>,
) -> Option<((usize, usize), OpenList)> {
    [OpenList::Out, OpenList::In, OpenList::Other]
        .into_iter()
        .find_map(|list| {
            let to = st1.next(list, 0, pace)?;
            let from = st0.next(list, 0, pace)?;
            Some(((from, to), list))
        })
}

/// Whether `g0` is isomorphic to `g1`, or with `subgraph` to a
/// node-induced subgraph of it, edges matching when their weights are
/// equal (module documentation). `pace` stopping makes the answer
/// meaningless.
pub(crate) fn is_isomorphic<Ty: EdgeType, G: Gate>(
    g0: &Graph<(), u32, Ty>,
    g1: &Graph<(), u32, Ty>,
    subgraph: bool,
    pace: &mut Pace<G>,
) -> bool {
    let (n0, n1) = (g0.node_count(), g1.node_count());
    let (m0, m1) = (g0.edge_count(), g1.edge_count());
    let fits = if subgraph {
        n0 <= n1 && m0 <= m1
    } else {
        n0 == n1 && m0 == m1
    };
    if !fits {
        return false;
    }
    if n0 == 0 {
        return true;
    }
    let (mut st0, mut st1) = (Vf2State::new(g0), Vf2State::new(g1));
    let mut stack = vec![Frame::Outer];
    while let Some(frame) = stack.pop() {
        if !pace.go(1) {
            return false;
        }
        let (nodes, list) = match frame {
            Frame::Outer => {
                if let Some((nodes, list)) = next_candidate(&st0, &st1, pace) {
                    stack.push(Frame::Inner(nodes, list));
                }
                continue;
            }
            Frame::Unwind(nodes, list) => {
                let work = st0.pop_mapping(nodes.0) + st1.pop_mapping(nodes.1);
                if !pace.go(work) {
                    return false;
                }
                (nodes, list)
            }
            Frame::Inner(nodes, list) => {
                if is_feasible(&st0, &st1, nodes, pace) {
                    let work =
                        st0.push_mapping(nodes.0, nodes.1) + st1.push_mapping(nodes.1, nodes.0);
                    if !pace.go(work) {
                        return false;
                    }
                    if st0.generation == n0 {
                        return true;
                    }
                    let open = if subgraph {
                        st0.out_size <= st1.out_size && st0.ins_size <= st1.ins_size
                    } else {
                        st0.out_size == st1.out_size && st0.ins_size == st1.ins_size
                    };
                    if open {
                        stack.push(Frame::Unwind(nodes, list));
                        stack.push(Frame::Outer);
                        continue;
                    }
                    st0.pop_mapping(nodes.0);
                    st1.pop_mapping(nodes.1);
                }
                (nodes, list)
            }
        };
        // The next node of the other graph to try for the same node.
        if let Some(to) = st1.next(list, nodes.1 + 1, pace) {
            stack.push(Frame::Inner((nodes.0, to), list));
        }
    }
    false
}

fn run_isomorphic(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    vf2(r, false)
}

fn run_isomorphic_subgraph(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    vf2(r, true)
}

fn run_bipartite(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => bipartite(p, r))
}

/// rustworkx's `two_color` (module documentation): the side of each
/// node, or `None` when the projection is not bipartite.
///
/// # Errors
///
/// The status check's error.
fn two_color<I: Ix>(p: &DiskProjection<I>, sched: &Sched) -> Result<Option<Vec<u8>>, Error> {
    let mut pace = Pace::new(sched);
    let n = p.node_count();
    let mut colors: Vec<Option<u8>> = vec![None; n];
    for node in 0..n {
        pace.step(1)?;
        if colors[node].is_some() {
            continue;
        }
        let mut queue = vec![node];
        trace!("colour", "{node} 1");
        colors[node] = Some(1);
        while let Some(v) = queue.pop() {
            let v_color = colors[v].expect("coloured");
            let color = 1 - v_color;
            for (w, _) in p.out(v).chain(p.inc(v)) {
                pace.step(1)?;
                let w = w.index();
                match colors[w] {
                    Some(c) if c == v_color => {
                        trace!("conflict", "{v} {w}");
                        return Ok(None);
                    }
                    Some(_) => {}
                    None => {
                        trace!("colour", "{w} {color}");
                        colors[w] = Some(color);
                        queue.push(w);
                    }
                }
            }
        }
    }
    Ok(Some(
        colors.into_iter().map(|c| c.expect("coloured")).collect(),
    ))
}

fn bipartite<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    r.mem.grow(3 * p.node_count() * size_of::<usize>())?;
    let sides = two_color(p, r.sched)?;
    let mut rows = OutRows::new();
    if let Some(sides) = &sides {
        for (v, side) in sides.iter().enumerate() {
            r.emit(
                &mut rows,
                vec![id_value(p, v), Value::Int(i64::from(*side))],
            )?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: vec![("bipartite", Value::Bool(sides.is_some()))],
    })
}

fn run_tournament(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => tournament(p, r))
}

fn tournament<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    // graphalgs `is_tournament`: `n (n − 1) / 2` edges, no self-loop and
    // no node pair joined twice in either direction. The edges are sorted
    // by unordered pair on disk (design Q5 §5.6) instead of a hash set:
    // a pair seen twice is adjacent in the sorted order.
    let mut pairs = RunCsr::new(r.mem, n, false, Equal::Keep);
    let mut m = 0usize;
    let mut is_tournament = true;
    let mut pace = Pace::new(r.sched);
    for u in 0..n {
        pace.step(1)?;
        for (v, _) in p.out(u) {
            pace.step(1)?;
            let v = v.index();
            m += 1;
            if u == v {
                is_tournament = false;
            }
            pairs.push(r.mem, u.min(v), u.max(v), m as u64, 0)?;
        }
    }
    p.check()?;
    is_tournament &= 2 * m == n * n.saturating_sub(1);
    let pairs = Derived::new(pairs.finish(r.mem)?, p.sticky_arc());
    if is_tournament {
        'pairs: for a in 0..n {
            let mut last = None;
            for b in pairs.of(a) {
                pace.step(1)?;
                if last == Some(b) {
                    is_tournament = false;
                    break 'pairs;
                }
                last = Some(b);
            }
        }
        pairs.check()?;
    }
    drop(pairs);
    // graphalgs `is_tournament_transitive`: no three nodes x → y → z → x,
    // over the sorted successor lists on disk.
    let mut transitive = is_tournament;
    if is_tournament {
        let t = super::derived::targets(p, r.mem)?;
        'outer: for x in 0..n {
            for y in t.of(x) {
                if y == x {
                    continue;
                }
                for z in t.of(y) {
                    pace.step(1)?;
                    if z != y && z != x && t.of(z).contains(x) {
                        transitive = false;
                        break 'outer;
                    }
                }
            }
        }
        t.check()?;
    }
    one_row(r, vec![Value::Bool(is_tournament), Value::Bool(transitive)])
}

fn run_graphlike(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let degrees: Vec<usize> = r
        .cfg
        .ints("degreeSequence")
        .into_iter()
        .map(|d| usize::try_from(d).unwrap_or(usize::MAX))
        .collect();
    // The list twice (the configuration's copy and `degrees`), the heap and
    // the values taken from it.
    r.mem.grow(degrees.len() * 4 * size_of::<usize>())?;
    let ok = graphlike(&degrees, &mut Pace::new(r.sched));
    r.sched.status()?;
    one_row(r, vec![Value::Bool(ok)])
}

/// graphalgs `is_degree_sequence_graphlike` (module documentation).
/// `pace` stopping makes the answer meaningless.
pub(crate) fn graphlike<G: Gate>(degrees: &[usize], pace: &mut Pace<G>) -> bool {
    use std::collections::BinaryHeap;
    if degrees.iter().fold(0usize, |a, d| a.wrapping_add(*d)) % 2 == 1 {
        return false;
    }
    let mut heap: BinaryHeap<usize> = degrees.iter().copied().filter(|d| *d > 0).collect();
    let mut temp = Vec::with_capacity(heap.len());
    while let Some(d) = heap.pop() {
        trace!("pop", "{d} {}", heap.len());
        if d > heap.len() {
            return false;
        }
        for _ in 0..d {
            if !pace.go(1) {
                return false;
            }
            match heap.pop() {
                Some(x) => temp.push(x - 1),
                None => return false,
            }
        }
        for x in temp.drain(..) {
            if x != 0 {
                heap.push(x);
            }
        }
    }
    true
}

fn run_closure(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => closure_reduction(p, r, true))
}

fn run_reduction(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => closure_reduction(p, r, false))
}

/// The transitive closure (`closure`) or reduction of the projection
/// (module documentation).
fn closure_reduction<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    closure: bool,
) -> Result<Output, Error> {
    let n = p.node_count();
    let order: Vec<usize> = kernels::levels(p, r.sched, r.mem)?
        .into_iter()
        .flatten()
        .collect();
    if order.len() != n {
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: the projection holds a cycle",
        ));
    }
    trace!("order", "{order:?}");
    let widest = (0..n).map(|v| p.out_degree(v)).max().unwrap_or(0);
    // `order` and `position`, the rows' ends and `targets`; `succ` and
    // `slots`.
    r.mem
        .grow(5 * n * size_of::<usize>() + 3 * widest * size_of::<usize>() + n)?;
    let mut position = vec![0usize; n];
    for (ix, &v) in order.iter().enumerate() {
        position[v] = ix;
    }
    let mut pace = Pace::new(r.sched);
    // petgraph's `dag_transitive_reduction_closure`, nodes named by their
    // position in `order`. Row `i` of the closure is
    // `closed[rows[i].0..rows[i].1]`; rows are built from the last.
    let mut closed: Vec<usize> = Vec::new();
    let mut rows = vec![(0usize, 0usize); n];
    let mut reduced: Vec<usize> = Vec::new();
    let mut kept = vec![(0usize, 0usize); if closure { 0 } else { n }];
    if !closure {
        r.mem.grow(2 * n * size_of::<usize>())?;
    }
    let mut mark = vec![false; n];
    let mut succ: Vec<usize> = Vec::with_capacity(widest);
    for i in (0..n).rev() {
        succ.clear();
        for (w, _) in p.out(order[i]) {
            pace.step(1)?;
            succ.push(position[w.index()]);
        }
        // The algorithm relies on topologically sorted successors.
        succ.sort_unstable();
        succ.dedup();
        let (start, first) = (closed.len(), reduced.len());
        for &x in &succ {
            pace.step(1)?;
            if mark[x] {
                continue;
            }
            if !closure {
                r.mem.push(&mut reduced, x)?;
            }
            r.mem.push(&mut closed, x)?;
            for k in rows[x].0..rows[x].1 {
                pace.step(1)?;
                let y = closed[k];
                if !mark[y] {
                    mark[y] = true;
                    r.mem.push(&mut closed, y)?;
                }
            }
        }
        rows[i] = (start, closed.len());
        if !closure {
            kept[i] = (first, reduced.len());
        }
        for &y in &closed[start..] {
            mark[y] = false;
        }
    }
    let (picked, ends) = if closure {
        (closed, rows)
    } else {
        drop(closed);
        (reduced, kept)
    };
    let mut rows = OutRows::new();
    let mut targets: Vec<usize> = Vec::with_capacity(n);
    let mut slots: Vec<(usize, usize)> = Vec::with_capacity(if closure { 0 } else { widest });
    for (u, &i) in position.iter().enumerate() {
        pace.step(1)?;
        targets.clear();
        targets.extend(picked[ends[i].0..ends[i].1].iter().map(|&j| order[j]));
        targets.sort_unstable();
        if !closure && !targets.is_empty() {
            slots.clear();
            for (w, s) in p.out(u) {
                pace.step(1)?;
                slots.push((w.index(), s));
            }
            slots.sort_unstable();
        }
        for &v in &targets {
            pace.step(1)?;
            let mut row = vec![id_value(p, u), id_value(p, v)];
            if !closure {
                // The first slot of the first edge to `v`.
                let k = slots.partition_point(|&(w, _)| w < v);
                let Some(&(_, slot)) = slots.get(k).filter(|(w, _)| *w == v) else {
                    // Only a failed read of the projection loses an edge.
                    p.check()?;
                    return Err(crate::query::expr::internal("a reduction edge is no edge"));
                };
                row.push(Value::Int(p.edge_id(slot).cast_signed()));
            }
            r.emit(&mut rows, row)?;
        }
    }
    p.check()?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

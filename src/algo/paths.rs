//! The shortest and weighted paths family (rmp #64): ALG-013 unweighted
//! shortest paths, ALG-014 Dijkstra, ALG-015 bidirectional Dijkstra,
//! ALG-018 A*, ALG-019 Bellman-Ford, ALG-020 negative-cycle detection,
//! ALG-021 SPFA, ALG-023 delta-stepping, ALG-024 Johnson, ALG-025
//! Floyd-Warshall, ALG-026 Seidel, ALG-027 all-pairs shortest distances,
//! ALG-028 all shortest paths between two nodes, ALG-029 Yen's k shortest
//! paths, ALG-030 length of the k-th shortest path, ALG-031 all simple
//! paths, ALG-032 longest path in a DAG.
//!
//! * **Costs.** `relationshipWeightProperty` names the edge property each
//!   edge costs; without it every edge costs 1.0, as GDS's unweighted
//!   graphs. Entries that need non-negative costs (014, 015, 018, 023,
//!   027, 028, 029, 030) fail with 22N11 on a negative or NaN cost, the
//!   others on a cost of NaN or `-Infinity`. An edge of cost `Infinity`
//!   leads nowhere, where GDS's Dijkstra gives a row of that cost, except in
//!   032, whose rows show it, as GDS's (rmp #483). A
//!   negative cycle fails 021, 024 and 025 with 22N11. A path's edge
//!   between two nodes is the cheapest one ([`kernels::best_slot`]).
//! * **Rows.** Path entries return PathRows ([`kernels::path_row`]); a
//!   path from a node to itself is one row of cost 0, as GDS's and
//!   NetworkX's results hold it. Rows are in source, then target, index
//!   order, except where noted.
//! * **Calls.** 009-style single-worker entries call petgraph 0.8.3 where
//!   it has the function: `spfa` (021). 018, 020, 025 and 030 port its
//!   functions ([`petgraph_astar`], [`petgraph_negative_cycle`],
//!   [`floyd`], [`k_shortest_costs`]), so that they check the statement's status
//!   (rmp #417) or reserve the growth of their heap (rmp #175, #416).
//! * **Parallel entries** (TS-25 Parallelism): 019 runs synchronous
//!   Bellman-Ford rounds, each node pulling over its incoming edges what
//!   the previous round settled, so a round's result is the same at any
//!   `concurrency` (GDS's `paths/bellmanford/BellmanFord.java` relaxes a
//!   shared frontier instead; studied); 023 is delta-stepping with each
//!   bucket's light and heavy relaxations computed by blocks and applied
//!   in block order, the method of LAGraph @ `7543de1f3103`
//!   `src/algorithm/LAGr_SingleSourceShortestPath.c` (BSD-2-Clause,
//!   method only, no code); 024 and 027 run one Dijkstra (or
//!   breadth-first search) per source, sources split into blocks, as
//!   petgraph's `parallel_johnson` maps sources in parallel (below); 029
//!   computes the spur paths of a round by blocks of spur nodes; 032
//!   computes each topological level's distances by blocks
//!   ([`kernels::levels`]).
//!
//! **Origins.**
//!
//! * [`johnson`]: petgraph 0.8.3 `src/algo/johnson.rs` (`parallel_johnson`,
//!   `johnson_reweight`, MIT OR Apache-2.0, used under MIT; licence text
//!   in [`super::projection`]): reweight by the distances from a virtual
//!   source that reaches every node at cost 0, run Dijkstra from every
//!   source on the reweighted costs, undo the reweighting. Modified: the
//!   reweighting runs the synchronous Bellman-Ford rounds of 019, and
//!   rayon's `par_iter` is replaced by blocks.
//! * [`bidirectional`]: petgraph 0.8.3 `src/algo/dijkstra.rs`
//!   (`bidirectional_dijkstra`; MIT, as above): two heaps, a forward
//!   search over outgoing and a backward search over incoming edges, and
//!   the stop rule `d(u) + d(v) ≥ best`. Modified: each side keeps a
//!   predecessor per node and the best meeting edge, so the path is
//!   returned with its cost.
//! * [`petgraph_astar`]: petgraph 0.8.3 `src/algo/astar.rs` (`astar`; MIT,
//!   as above): the same heap, pushes and pops. Modified: dense arrays
//!   instead of hash maps, the growth of the heap reserved first, and a
//!   status check per pop.
//! * [`petgraph_negative_cycle`]: petgraph 0.8.3
//!   `src/algo/bellman_ford.rs` (`find_negative_cycle`,
//!   `bellman_ford_initialize_relax`; MIT, as above). Modified: a status
//!   check per node of a pass.
//! * [`floyd`]: petgraph 0.8.3 `src/algo/floyd_warshall.rs`
//!   (`_floyd_warshall_path`) and `src/algo/mod.rs` (`overflowing_add` of
//!   `f64`; MIT, as above). Modified: one flat matrix, read in order into
//!   the rows instead of copied into a hash map, and a status check per
//!   row of a pass.
//! * [`yens`]: pathfinding @ `cd4600b36ec0` `src/directed/yen.rs` (`yen`,
//!   `prefix_costs`; Apache-2.0/MIT, used under MIT; copyright and
//!   licence below): the candidate heap ordered by cost then length, the
//!   spur loop from each route's spur index, the removed edges and root
//!   nodes, the equal-cost pops. Modified: paths are sequences of edges,
//!   so parallel edges give distinct paths, as GDS's Yen's keeps them
//!   (GDS `paths/yens/Yens.java`, studied); the spur paths of a round are
//!   computed in parallel, by waves of a bounded number, and merged in spur
//!   order; every route kept is reserved first, since their number is the
//!   caller's `k` (rmp #416).
//! * [`seidel`]: graphalgs @ `1f8a412ef4af` `src/shortest_path/seidel.rs`
//!   (`seidel`, `apd`; MIT, "Copyright (c) 2021 PrototypeRailGun",
//!   licence below): the APD recursion on 0/1 adjacency matrices.
//!   Modified: each level of the recursion reserves the matrix it keeps
//!   (rmp #416), nalgebra 0.35 instead of 0.33, no `unsafe` uninitialised
//!   matrices, and one run per connected component, since APD only ends
//!   on a connected graph.
//! * [`all_simple`]: MAGE @ `c72636014a8b`
//!   `cpp/algo_module/algorithm/algo.cpp` (`PathFinder`,
//!   `UpdateRelationshipDirection`, `DFS`; Apache-2.0, see
//!   `LICENSE-APACHE`; Memgraph Ltd., no copyright line in the file),
//!   ported with an explicit stack instead of recursion.
//!
//! pathfinding's licence (`Cargo.toml` `license = "Apache-2.0/MIT"`,
//! author Samuel Tardieu; the repository holds no licence file, so the
//! MIT text is quoted from the MIT licence):
//!
//! > Copyright (c) Samuel Tardieu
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
//! graphalgs's licence (`LICENSE` @ `1f8a412ef4af`): the MIT licence
//! above, with "Copyright (c) 2021 PrototypeRailGun".

use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use nalgebra::DMatrix;
use petgraph::visit::EdgeRef;

use super::config::{Def, Key, PATH_WRITE as PATH_WRITE_KEYS, Ty};
use super::kernels::{self, MinScored, NONE, SearchHeap, Tree, id_value, node_index, path_row};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, with_projection};
use super::sched::BlockRows;
use super::traversal::{HighWater, key_node, key_nodes, path_value_bytes, reserve_names};
use super::{
    Arg, ArgDefault, Entry, NODE_WRITE_COLUMNS, OutRows, Output, PATH_ROWS, PATH_WRITE, Run,
    WriteKind,
};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::types::Value;

const WEIGHT: Key = Key::new("relationshipWeightProperty", Ty::Str, Def::Absent);

const DISTANCE_COLUMNS: &[&str] = &["sourceNodeId", "targetNodeId", "distance"];

/// The shape of a path entry with a write mode.
const fn path_entry(
    algs: &'static [u16],
    stream: &'static str,
    write: &'static str,
    keys: &'static [Key],
    run: fn(&mut Run<'_, '_>) -> Result<Output, Error>,
) -> Entry {
    Entry {
        algs,
        stream,
        write: Some(write),
        keys,
        edge_props: &["relationshipWeightProperty"],
        stream_columns: PATH_ROWS,
        write_columns: PATH_WRITE,
        run,
        write_keys: PATH_WRITE_KEYS,
        write_kind: WriteKind::PathRels { cycle: None },
        ..Entry::BASE
    }
}

/// The shape of an all-pairs distance entry.
const fn distance_entry(
    algs: &'static [u16],
    stream: &'static str,
    parallel: bool,
    run: fn(&mut Run<'_, '_>) -> Result<Output, Error>,
) -> Entry {
    Entry {
        algs,
        stream,
        keys: &[WEIGHT],
        parallel,
        edge_props: &["relationshipWeightProperty"],
        stream_columns: DISTANCE_COLUMNS,
        run,
        ..Entry::BASE
    }
}

/// ALG-013: `gds.unweightedShortestPaths.stream` and `.write`.
pub(crate) const UNWEIGHTED: Entry = Entry {
    edge_props: &[],
    ..path_entry(
        &[13],
        "gds.unweightedShortestPaths.stream",
        "gds.unweightedShortestPaths.write",
        &[
            Key::new("sourceNode", Ty::Node, Def::Absent),
            Key::new("targetNode", Ty::Node, Def::Absent),
        ],
        run_unweighted,
    )
};

/// ALG-014: `gds.shortestPath.dijkstra.stream` and `.write`.
pub(crate) const DIJKSTRA: Entry = path_entry(
    &[14],
    "gds.shortestPath.dijkstra.stream",
    "gds.shortestPath.dijkstra.write",
    &[
        Key::new("sourceNode", Ty::Node, Def::Required),
        Key::new("targetNode", Ty::Node, Def::Absent),
        Key::new("targetNodes", Ty::Nodes, Def::EmptyList),
        WEIGHT,
    ],
    run_dijkstra,
);

/// ALG-014: `gds.allShortestPaths.dijkstra.stream` and `.write`.
pub(crate) const DIJKSTRA_ALL: Entry = path_entry(
    &[14],
    "gds.allShortestPaths.dijkstra.stream",
    "gds.allShortestPaths.dijkstra.write",
    &[Key::new("sourceNode", Ty::Node, Def::Required), WEIGHT],
    run_dijkstra_all,
);

const PAIR_KEYS: &[Key] = &[
    Key::new("sourceNode", Ty::Node, Def::Required),
    Key::new("targetNode", Ty::Node, Def::Required),
    WEIGHT,
];

/// ALG-015: `gds.bidirectionalDijkstra.stream` and `.write`.
pub(crate) const BIDIRECTIONAL: Entry = path_entry(
    &[15],
    "gds.bidirectionalDijkstra.stream",
    "gds.bidirectionalDijkstra.write",
    PAIR_KEYS,
    run_bidirectional,
);

/// ALG-018: `gds.shortestPath.astar.stream` and `.write`.
pub(crate) const ASTAR: Entry = Entry {
    node_props: &["latitudeProperty", "longitudeProperty"],
    ..path_entry(
        &[18],
        "gds.shortestPath.astar.stream",
        "gds.shortestPath.astar.write",
        &[
            Key::new("sourceNode", Ty::Node, Def::Required),
            Key::new("targetNode", Ty::Node, Def::Required),
            Key::new("latitudeProperty", Ty::Str, Def::Required),
            Key::new("longitudeProperty", Ty::Str, Def::Required),
            WEIGHT,
        ],
        run_astar,
    )
};

/// ALG-019: `gds.bellmanFord.stream` and `.write`.
pub(crate) const BELLMAN_FORD: Entry = Entry {
    algs: &[19],
    stream: "gds.bellmanFord.stream",
    write: Some("gds.bellmanFord.write"),
    keys: &[Key::new("sourceNode", Ty::Node, Def::Required), WEIGHT],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &[
        "index",
        "sourceNode",
        "targetNode",
        "totalCost",
        "nodeIds",
        "costs",
        "route",
        "isNegativeCycle",
    ],
    write_columns: &[
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "postProcessingMillis",
        "relationshipsWritten",
        "containsNegativeCycle",
        "configuration",
    ],
    run: run_bellman_ford,
    write_keys: &[
        Key::new("writeRelationshipType", Ty::Str, Def::Required),
        Key::new("writeNodeIds", Ty::Bool, Def::Bool(false)),
        Key::new("writeCosts", Ty::Bool, Def::Bool(false)),
        Key::new("writeNegativeCycles", Ty::Bool, Def::Bool(false)),
    ],
    write_kind: WriteKind::PathRels { cycle: Some(7) },
    ..Entry::BASE
};

/// ALG-020: `gds.findNegativeCycle.stream`.
pub(crate) const NEGATIVE_CYCLE: Entry = Entry {
    algs: &[20],
    stream: "gds.findNegativeCycle.stream",
    keys: &[Key::new("sourceNode", Ty::Node, Def::Required), WEIGHT],
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &["nodeIds", "path"],
    run: run_negative_cycle,
    ..Entry::BASE
};

/// ALG-021: `gds.spfa.stream` and `.write`.
pub(crate) const SPFA: Entry = path_entry(
    &[21],
    "gds.spfa.stream",
    "gds.spfa.write",
    &[Key::new("sourceNode", Ty::Node, Def::Required), WEIGHT],
    run_spfa,
);

/// ALG-023: `gds.allShortestPaths.delta.stream` and `.write`.
pub(crate) const DELTA: Entry = Entry {
    parallel: true,
    ..path_entry(
        &[23],
        "gds.allShortestPaths.delta.stream",
        "gds.allShortestPaths.delta.write",
        &[
            Key::new("sourceNode", Ty::Node, Def::Required),
            Key::new(
                "delta",
                Ty::Float {
                    min: f64::MIN_POSITIVE,
                    max: f64::INFINITY,
                    max_open: true,
                },
                Def::Float(2.0),
            ),
            WEIGHT,
        ],
        run_delta,
    )
};

/// ALG-024: `gds.johnson.stream`.
pub(crate) const JOHNSON: Entry = distance_entry(&[24], "gds.johnson.stream", true, run_johnson);

/// ALG-025: `gds.floydWarshall.stream`.
pub(crate) const FLOYD_WARSHALL: Entry =
    distance_entry(&[25], "gds.floydWarshall.stream", false, run_floyd);

/// ALG-026: `gds.seidel.stream`.
pub(crate) const SEIDEL: Entry = Entry {
    keys: &[],
    edge_props: &[],
    undirected: true,
    ..distance_entry(&[26], "gds.seidel.stream", false, run_seidel)
};

/// ALG-027: `gds.allShortestPaths.stream`.
pub(crate) const ALL_PAIRS: Entry =
    distance_entry(&[27], "gds.allShortestPaths.stream", true, run_all_pairs);

/// ALG-028: `gds.allShortestPathsBetweenNodes.stream` and `.write`.
pub(crate) const ALL_SHORTEST_BETWEEN: Entry = path_entry(
    &[28],
    "gds.allShortestPathsBetweenNodes.stream",
    "gds.allShortestPathsBetweenNodes.write",
    PAIR_KEYS,
    run_all_shortest_between,
);

/// ALG-029: `gds.shortestPath.yens.stream` and `.write`.
pub(crate) const YENS: Entry = Entry {
    parallel: true,
    ..path_entry(
        &[29],
        "gds.shortestPath.yens.stream",
        "gds.shortestPath.yens.write",
        &[
            Key::new("sourceNode", Ty::Node, Def::Required),
            Key::new("targetNode", Ty::Node, Def::Required),
            Key::new("k", Ty::Int { min: 1 }, Def::Required),
            WEIGHT,
        ],
        run_yens,
    )
};

/// ALG-030: `gds.kShortestPath.stream` and `.write`.
pub(crate) const K_SHORTEST: Entry = Entry {
    algs: &[30],
    stream: "gds.kShortestPath.stream",
    write: Some("gds.kShortestPath.write"),
    keys: &[
        Key::new("sourceNode", Ty::Node, Def::Required),
        Key::new("k", Ty::Int { min: 1 }, Def::Required),
        Key::new("targetNode", Ty::Node, Def::Absent),
        WEIGHT,
    ],
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &["nodeId", "cost"],
    write_columns: NODE_WRITE_COLUMNS,
    run: run_k_shortest,
    write_kind: WriteKind::NodeProp { id: 0, value: 1 },
    ..Entry::BASE
};

/// ALG-031: `algo.all_simple_paths`.
pub(crate) const ALL_SIMPLE_PATHS: Entry = Entry {
    algs: &[31],
    stream: "algo.all_simple_paths",
    stream_columns: &["path"],
    run: run_all_simple,
    args: &[
        Arg::new("start_node", ArgDefault::Required),
        Arg::new("end_node", ArgDefault::Required),
        Arg::new("relationship_types", ArgDefault::Required),
        Arg::new("max_length", ArgDefault::Required),
    ],
    edge_types: true,
    ..Entry::BASE
};

/// ALG-032: `gds.dag.longestPath.stream`.
pub(crate) const LONGEST_PATH: Entry = Entry {
    algs: &[32],
    stream: "gds.dag.longestPath.stream",
    keys: &[WEIGHT],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    stream_columns: PATH_ROWS,
    run: run_longest_path,
    ..Entry::BASE
};

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

/// Whether the run is weighted.
fn weighted(r: &Run<'_, '_>) -> bool {
    r.cfg.str("relationshipWeightProperty").is_some()
}

/// Fails with 22N11 when an edge of the orientation costs a negative
/// amount or NaN.
pub(super) fn non_negative<I: Ix>(p: &DiskProjection<I>, weighted: bool) -> Result<(), Error> {
    if weighted && p.edge_values(0).any(|w| w.is_nan() || w < 0.0) {
        return Err(invalid(
            "the relationship weights must be numbers of at least 0",
        ));
    }
    Ok(())
}

/// Fails with 22N11 when an edge costs NaN or `-Infinity`: a path over
/// either has no cost that another path can be compared with.
pub(super) fn numeric<I: Ix>(p: &DiskProjection<I>, weighted: bool) -> Result<(), Error> {
    if weighted
        && p.edge_values(0)
            .any(|w| w.is_nan() || w == f64::NEG_INFINITY)
    {
        return Err(invalid(
            "a relationship weight is not a number or is -Infinity",
        ));
    }
    Ok(())
}

fn negative_cycle() -> Error {
    invalid("the projection holds a negative cycle")
}

fn rows_output(rows: OutRows) -> Output {
    Output::Rows {
        rows,
        extra: Vec::new(),
    }
}

/// The bytes a path row holds per node of its path at most (rmp #416). The
/// path's nodes and edges, two vectors that double as they grow, 32 bytes;
/// its costs, 16; the row's values, 24 in each of two lists and 16 in the
/// path, and one of the lists again as a vector, 32 at most; the row's
/// encoding, 18 bytes in the lists and up to 20 in the path, in a buffer
/// that doubles too and stays for the next row. So 76 + 128 bytes while the
/// values are built, and 48 + 64 + 114 while they are encoded.
const PATH_ROW: usize = 232;

/// The path rows of an entry. What a row holds is reserved before it is
/// built, for the longest path so far, not for `n` nodes: most paths are far
/// shorter.
#[derive(Default)]
struct PathRows {
    rows: OutRows,
    held: HighWater,
}

impl PathRows {
    /// Reserves the row of a path of `nodes` nodes, the lists it is made
    /// from included.
    fn fit(&mut self, r: &mut Run<'_, '_>, nodes: usize) -> Result<(), Error> {
        let bytes = nodes.saturating_mul(PATH_ROW).saturating_add(1024);
        self.held.fit(r.mem, bytes)
    }

    /// Emits the path row of `nodes` joined by `slots`, and the column
    /// `last` after it, if any.
    fn push<I: Ix>(
        &mut self,
        p: &DiskProjection<I>,
        r: &mut Run<'_, '_>,
        (nodes, slots, costs): (&[usize], &[usize], &[f64]),
        last: Option<Value>,
    ) -> Result<(), Error> {
        self.fit(r, nodes.len())?;
        let mut row = path_row(p, self.rows.len(), nodes, slots, costs);
        row.extend(last);
        r.emit(&mut self.rows, row)
    }

    /// As [`PathRows::push`], for the path of `tree` to `target`, if
    /// reached.
    fn tree<I: Ix>(
        &mut self,
        p: &DiskProjection<I>,
        r: &mut Run<'_, '_>,
        tree: &Tree,
        target: usize,
        last: Option<Value>,
    ) -> Result<(), Error> {
        self.fit(r, path_len(tree, target))?;
        if let Some((nodes, slots)) = tree.walk(target) {
            let costs = tree.costs(&nodes);
            self.push(p, r, (&nodes, &slots, &costs), last)?;
        }
        Ok(())
    }

    fn output(self) -> Output {
        rows_output(self.rows)
    }
}

/// The nodes that [`Tree::walk`] lists for `target`, or passes before it
/// finds a cycle.
fn path_len(tree: &Tree, target: usize) -> usize {
    let (mut len, mut v) = (1, target);
    while tree.pred[v] != NONE && len <= tree.pred.len() {
        v = tree.pred[v];
        len += 1;
    }
    len
}

/// The costs along the edges `slots`, from 0.
fn costs_along<I: Ix>(p: &DiskProjection<I>, w: bool, slots: &[usize]) -> Vec<f64> {
    let mut costs = Vec::with_capacity(slots.len() + 1);
    let mut total = 0.0;
    costs.push(total);
    for slot in slots {
        total += kernels::cost(p, w, *slot);
        costs.push(total);
    }
    costs
}

fn run_unweighted(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => unweighted(p, r))
}

/// The bytes [`bfs_tree`] holds for `n` nodes: the tree and its queue.
fn bfs_bytes(n: usize) -> usize {
    n * (size_of::<f64>() + 3 * size_of::<usize>())
}

/// A breadth-first tree from `source` over outgoing (`forward`) or
/// incoming edges, each edge costing 1.
fn bfs_tree<I: Ix>(p: &DiskProjection<I>, source: usize, forward: bool) -> Tree {
    let mut t = Tree::new(p.node_count());
    t.dist[source] = 0.0;
    // Each node enters once.
    let mut queue = Vec::with_capacity(p.node_count());
    queue.push(source);
    let mut at = 0;
    while let Some(&v) = queue.get(at) {
        at += 1;
        let adj = if forward { p.out(v) } else { p.inc(v) };
        for (w, slot) in adj {
            let w = w.index();
            if t.dist[w].is_infinite() {
                trace!("visit", "{w} from {v}");
                t.dist[w] = t.dist[v] + 1.0;
                t.pred[w] = v;
                t.slot[w] = slot;
                queue.push(w);
            }
        }
    }
    t
}

fn unweighted<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let source = match r.cfg.get("sourceNode") {
        Value::Null => None,
        v => Some(node_index(p, v, "sourceNode")?),
    };
    let target = match r.cfg.get("targetNode") {
        Value::Null => None,
        v => Some(node_index(p, v, "targetNode")?),
    };
    r.mem.grow(bfs_bytes(n))?;
    let mut rows = PathRows::default();
    match (source, target) {
        (Some(s), Some(t)) => {
            let tree = bfs_tree(p, s, true);
            rows.tree(p, r, &tree, t, None)?;
        }
        (Some(s), None) => {
            let tree = bfs_tree(p, s, true);
            for t in 0..n {
                rows.tree(p, r, &tree, t, None)?;
            }
        }
        (None, Some(t)) => {
            // Paths to `t`: the tree of incoming edges from `t`, read
            // backwards.
            let tree = bfs_tree(p, t, false);
            for s in 0..n {
                rows.fit(r, path_len(&tree, s))?;
                if let Some((mut nodes, mut slots)) = tree.walk(s) {
                    nodes.reverse();
                    slots.reverse();
                    let costs: Vec<f64> = (0..nodes.len()).map(|i| i as f64).collect();
                    rows.push(p, r, (&nodes, &slots, &costs), None)?;
                }
            }
        }
        (None, None) => {
            for s in 0..n {
                r.mem.check_now()?;
                let tree = bfs_tree(p, s, true);
                for t in 0..n {
                    rows.tree(p, r, &tree, t, None)?;
                }
            }
        }
    }
    Ok(rows.output())
}

fn run_dijkstra(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => dijkstra_pairs(p, r))
}

fn dijkstra_pairs<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let mut targets = key_nodes(p, r, "targetNodes")?;
    if let Value::Node(_) = r.cfg.get("targetNode") {
        targets.insert(0, key_node(p, r, "targetNode")?);
    }
    if targets.is_empty() {
        return Err(invalid(
            "the configuration needs the key targetNode or targetNodes",
        ));
    }
    let mut seen = r.mem.vec(p.node_count(), false)?;
    targets.retain(|t| !std::mem::replace(&mut seen[*t], true));
    r.mem.grow(kernels::dijkstra_bytes(p.node_count()))?;
    let tree = kernels::dijkstra(p, s, w, None);
    let mut rows = PathRows::default();
    for t in targets {
        rows.tree(p, r, &tree, t, None)?;
    }
    Ok(rows.output())
}

fn run_dijkstra_all(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => dijkstra_all(p, r))
}

fn dijkstra_all<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    r.mem.grow(kernels::dijkstra_bytes(p.node_count()))?;
    let tree = kernels::dijkstra(p, s, w, None);
    let mut rows = PathRows::default();
    for t in 0..p.node_count() {
        rows.tree(p, r, &tree, t, None)?;
    }
    Ok(rows.output())
}

fn run_bidirectional(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => bidirectional_entry(p, r))
}

fn bidirectional_entry<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let t = key_node(p, r, "targetNode")?;
    let mut rows = PathRows::default();
    if let Some((nodes, slots, _)) = bidirectional(p, r.mem, w, s, t)? {
        rows.fit(r, nodes.len())?;
        let costs = costs_along(p, w, &slots);
        rows.push(p, r, (&nodes, &slots, &costs), None)?;
    }
    Ok(rows.output())
}

/// The nodes of a path, its edges and its cost.
type CostedPath = (Vec<usize>, Vec<usize>, f64);

/// Bidirectional Dijkstra from `s` to `t` (module documentation): the
/// path's nodes, edges and cost. The heaps grow with the edges, each growth
/// reserved first.
///
/// # Errors
///
/// As [`Mem::grow`].
fn bidirectional<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    w: bool,
    s: usize,
    t: usize,
) -> Result<Option<CostedPath>, Error> {
    if s == t {
        return Ok(Some((vec![s], Vec::new(), 0.0)));
    }
    let n = p.node_count();
    mem.grow(2 * kernels::tree_bytes(n))?;
    let (mut fwd, mut bwd) = (Tree::new(n), Tree::new(n));
    let (mut fvis, mut bvis) = (vec![false; n], vec![false; n]);
    fwd.dist[s] = 0.0;
    bwd.dist[t] = 0.0;
    let (mut fh, mut bh) = (BinaryHeap::new(), BinaryHeap::new());
    mem.push_heap(&mut fh, MinScored(0.0, s))?;
    mem.push_heap(&mut bh, MinScored(0.0, t))?;
    // The best meeting: cost, forward node, backward node, joining edge.
    let mut best: Option<(f64, usize, usize, usize)> = None;
    while let (Some(MinScored(_, u)), Some(MinScored(_, v))) = (fh.pop(), bh.pop()) {
        fvis[u] = true;
        bvis[v] = true;
        let (du, dv) = (fwd.dist[u], bwd.dist[v]);
        trace!("pop", "{u} {du:?} {v} {dv:?}");
        for (x, slot, c) in p.out_w(u, w) {
            let x = x.index();
            if !fvis[x] && du + c < fwd.dist[x] {
                fwd.dist[x] = du + c;
                fwd.pred[x] = u;
                fwd.slot[x] = slot;
                mem.push_heap(&mut fh, MinScored(du + c, x))?;
            }
            if bvis[x] {
                let total = du + c + bwd.dist[x];
                if best.is_none_or(|b| total < b.0) {
                    trace!("best", "{total:?} {u} {x}");
                    best = Some((total, u, x, slot));
                }
            }
        }
        for (x, slot, c) in p.inc_w(v, w) {
            let x = x.index();
            if !bvis[x] && dv + c < bwd.dist[x] {
                bwd.dist[x] = dv + c;
                bwd.pred[x] = v;
                bwd.slot[x] = slot;
                mem.push_heap(&mut bh, MinScored(dv + c, x))?;
            }
            if fvis[x] {
                let total = dv + c + fwd.dist[x];
                if best.is_none_or(|b| total < b.0) {
                    trace!("best", "{total:?} {x} {v}");
                    best = Some((total, x, v, slot));
                }
            }
        }
        if let Some(b) = best
            && du + dv >= b.0
        {
            trace!("stop", "{:?} >= {:?}", du + dv, b.0);
            return meeting_path(mem, &fwd, &bwd, b).map(Some);
        }
    }
    // A heap ran out before the stop rule held: the best meeting found
    // is the shortest path (petgraph returns no path here).
    trace!("fallback", "{best:?}");
    best.map(|b| meeting_path(mem, &fwd, &bwd, b)).transpose()
}

/// The path of the meeting `(cost, a, z, edge)` of [`bidirectional`]: from
/// the root of `fwd` to `a`, over `edge` to `z`, and to the root of `bwd`.
///
/// # Errors
///
/// As [`Mem::grow`].
fn meeting_path(
    mem: &mut Mem<'_>,
    fwd: &Tree,
    bwd: &Tree,
    (cost, a, z, slot): (f64, usize, usize, usize),
) -> Result<CostedPath, Error> {
    // The two halves, vectors that double as they grow, and the whole path,
    // for which the first half may be moved.
    mem.grow((path_len(fwd, a) + path_len(bwd, z)).saturating_mul(96))?;
    let (mut nodes, mut slots) = fwd.walk(a).expect("a met node is reached");
    let (mut back_nodes, mut back_slots) = bwd.walk(z).expect("a met node is reached");
    slots.push(slot);
    back_nodes.reverse();
    back_slots.reverse();
    nodes.extend(back_nodes);
    slots.extend(back_slots);
    Ok((nodes, slots, cost))
}

fn run_astar(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => astar(p, r))
}

/// GDS's A* heuristic: the haversine distance in nautical miles (GDS
/// `paths/astar/AStar.java` `HaversineHeuristic.distance`, studied:
/// `KM_TO_NM = 0.539957`, earth radius 6371 km).
pub(crate) fn haversine_nm(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const KM_TO_NM: f64 = 0.539957;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat / 2.0).sin().powi(2)
        + (d_lon / 2.0).sin().powi(2) * lat1.to_radians().cos() * lat2.to_radians().cos();
    6371.0 * KM_TO_NM * 2.0 * a.sqrt().asin()
}

/// The scores of a node in [`petgraph_astar`]: the estimated cost of a path
/// through it, the estimate from it to the target, the cost to it.
type Scores = (f64, f64, f64);

/// petgraph's `astar` (module documentation, Origins): the cost of the path
/// found from `s` to `t` and its nodes.
///
/// # Errors
///
/// As [`Mem::grow`]; 25N14 once the statement is stopped.
fn petgraph_astar<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    w: bool,
    s: usize,
    t: usize,
    estimate: impl Fn(usize) -> f64,
) -> Result<Option<(f64, Vec<usize>)>, Error> {
    let n = p.node_count();
    let mut scores = r.mem.vec(n, None::<Scores>)?;
    let mut pred = r.mem.vec(n, NONE)?;
    let mut visit_next = BinaryHeap::new();
    let h = estimate(s);
    let start = (0.0 + h, h, 0.0);
    scores[s] = Some(start);
    r.mem.push_heap(&mut visit_next, KMin(start, I::new(s)))?;
    while let Some(KMin(score, node)) = visit_next.pop() {
        r.mem.st.tick()?;
        let v = node.index();
        if v == t {
            let mut path = Vec::new();
            r.mem.push(&mut path, v)?;
            let mut u = v;
            while pred[u] != NONE {
                u = pred[u];
                r.mem.push(&mut path, u)?;
            }
            path.reverse();
            return Ok(Some((scores[v].unwrap_or(score).0, path)));
        }
        let g = score.2;
        // Expanded already at a lower cost.
        if scores[v].is_some_and(|old| old.2 < g) {
            continue;
        }
        scores[v] = Some(score);
        for (x, _, c) in p.out_w(v, w) {
            let next_g = g + c;
            let x_at = x.index();
            if scores[x_at].is_some_and(|old| next_g >= old.2) {
                continue;
            }
            let next_h = estimate(x_at);
            let next = (next_g + next_h, next_h, next_g);
            scores[x_at] = Some(next);
            pred[x_at] = v;
            r.mem.push_heap(&mut visit_next, KMin(next, x))?;
        }
    }
    Ok(None)
}

fn astar<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let t = key_node(p, r, "targetNode")?;
    let (lat, lon) = (&p.node_values(0, r.mem)?, &p.node_values(1, r.mem)?);
    if lat.iter().chain(lon.iter()).any(|x| x.is_nan()) {
        return Err(invalid(
            "every node needs a numeric latitude and longitude property",
        ));
    }
    let found = petgraph_astar(p, r, w, s, t, |v| {
        haversine_nm(lat[v], lon[v], lat[t], lon[t])
    })?;
    let mut rows = PathRows::default();
    trace!("petgraph", "{found:?}");
    if let Some((_, nodes)) = found {
        rows.fit(r, nodes.len())?;
        let (slots, costs) = kernels::path_edges(p, w, &nodes);
        rows.push(p, r, (&nodes, &slots, &costs), None)?;
    }
    Ok(rows.output())
}

/// Synchronous Bellman-Ford rounds (module documentation) from the nodes
/// `sources` start at 0 (every node when `sources` is empty, Johnson's
/// virtual source). Returns the tree and the nodes still changing in
/// round `n`, which lie on or after a negative cycle (empty if none).
fn bellman_ford_rounds<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    w: bool,
    sources: &[usize],
) -> Result<(Tree, Vec<usize>), Error> {
    let n = p.node_count();
    // Two rounds; then one round, the tree and the nodes still changing, a
    // list that doubles as it grows.
    r.mem.grow(n * 80)?;
    let mut cur: Vec<(f64, usize, usize, bool)> = vec![(f64::INFINITY, NONE, NONE, false); n];
    if sources.is_empty() {
        cur.fill((0.0, NONE, NONE, true));
    } else {
        for s in sources {
            cur[*s] = (0.0, NONE, NONE, true);
        }
    }
    let mut next = cur.clone();
    let mut changing = Vec::new();
    for round in 1..=n {
        let prev = &cur;
        let changed = r.sched.fill(&mut next, |_, range, out| {
            let mut any = false;
            for (o, v) in out.iter_mut().zip(range) {
                let (mut best, mut pred, mut slot, _) = prev[v];
                let mut moved = false;
                for (u, s, x) in p.inc_w(v, w) {
                    let u = u.index();
                    let pu = prev[u];
                    if !pu.3 || pu.0.is_infinite() {
                        continue;
                    }
                    let c = pu.0 + x;
                    if c < best {
                        best = c;
                        pred = u;
                        slot = s;
                        moved = true;
                    }
                }
                *o = (best, pred, slot, moved);
                any |= moved;
            }
            any
        })?;
        std::mem::swap(&mut cur, &mut next);
        trace!(
            "round",
            "{round} {:?}",
            cur.iter().map(|c| c.0).collect::<Vec<_>>()
        );
        #[cfg(test)]
        if let Some(key) = &r.sched.probe {
            rounds::record(key, round);
        }
        if !changed.iter().any(|c| *c) {
            break;
        }
        if round == n {
            changing.reserve_exact(n);
            changing.extend((0..n).filter(|v| cur[*v].3));
            trace!("stop", "changing {changing:?}");
        }
    }
    drop(next);
    let mut t = Tree::new(n);
    for (v, c) in cur.iter().enumerate() {
        t.dist[v] = c.0;
        t.pred[v] = c.1;
        t.slot[v] = c.2;
    }
    Ok((t, changing))
}

/// The rounds the last Bellman-Ford run of a database took (the
/// laboratory record of rmp #64), keyed as the worker-count probe.
#[cfg(test)]
pub(crate) mod rounds {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, PoisonError};

    static ROUNDS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

    pub(crate) fn record(key: &str, round: usize) {
        ROUNDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_string(), round);
    }

    pub(crate) fn take(key: &str) -> Option<usize> {
        ROUNDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
    }
}

/// A cycle: its nodes, the first again at the end, and its edges.
type Cycle = (Vec<usize>, Vec<usize>);

/// The negative cycles the predecessors of `changing` lead to, each once,
/// starting at its smallest node: nodes (closed) and edges.
///
/// # Errors
///
/// As [`Mem::grow`]; 25N14 once the statement is stopped.
pub(super) fn negative_cycles<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    w: bool,
    t: &Tree,
    changing: &[usize],
) -> Result<Vec<Cycle>, Error> {
    let n = p.node_count();
    let mut found: BTreeSet<Vec<usize>> = BTreeSet::new();
    let mut out = Vec::new();
    let mut back = Vec::new();
    for &start in changing {
        // Up to `n` steps per start (rmp #417).
        r.mem.check_now()?;
        let mut v = start;
        for _ in 0..n {
            if t.pred[v] == NONE {
                break;
            }
            v = t.pred[v];
        }
        if t.pred[v] == NONE {
            continue;
        }
        // Collect the cycle through v backwards.
        back.clear();
        r.mem.push(&mut back, v)?;
        let mut u = t.pred[v];
        while u != v && back.len() <= n {
            r.mem.push(&mut back, u)?;
            u = t.pred[u];
        }
        if u != v {
            continue;
        }
        back.reverse();
        // Rotate so the smallest node comes first.
        let at = (0..back.len()).min_by_key(|i| back[*i]).expect("a node");
        back.rotate_left(at);
        if found.contains(&back) {
            continue;
        }
        // The cycle in `found`, and its nodes and edges in `out`.
        r.mem
            .grow((3 * back.len() + 1) * size_of::<usize>() + VISITED_ENTRY)?;
        found.insert(back.clone());
        let mut nodes = Vec::with_capacity(back.len() + 1);
        nodes.extend_from_slice(&back);
        nodes.push(back[0]);
        let slots: Vec<usize> = nodes[1..].iter().map(|x| t.slot[*x]).collect();
        let weight: f64 = slots.iter().map(|s| kernels::cost(p, w, *s)).sum();
        if weight < 0.0 {
            r.mem.push(&mut out, (nodes, slots))?;
        }
    }
    Ok(out)
}

fn run_bellman_ford(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => bellman_ford(p, r))
}

fn bellman_ford<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    numeric(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let (tree, changing) = bellman_ford_rounds(p, r, w, &[s])?;
    let mut rows = PathRows::default();
    let cycles = if changing.is_empty() {
        Vec::new()
    } else {
        negative_cycles(p, r, w, &tree, &changing)?
    };
    let contains = !changing.is_empty();
    if contains {
        for (nodes, slots) in cycles {
            rows.fit(r, nodes.len())?;
            let costs = costs_along(p, w, &slots);
            rows.push(p, r, (&nodes, &slots, &costs), Some(Value::Bool(true)))?;
        }
    } else {
        for t in 0..p.node_count() {
            rows.tree(p, r, &tree, t, Some(Value::Bool(false)))?;
        }
    }
    Ok(Output::Rows {
        rows: rows.rows,
        extra: vec![("containsNegativeCycle", Value::Bool(contains))],
    })
}

fn run_negative_cycle(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => find_negative_cycle(p, r))
}

/// petgraph's `find_negative_cycle` (module documentation, Origins): the
/// nodes of a negative cycle reachable from `source`, if any.
///
/// # Errors
///
/// 25N14 once the statement is stopped.
fn petgraph_negative_cycle<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    w: bool,
    source: usize,
) -> Result<Option<Vec<usize>>, Error> {
    let n = p.node_count();
    let mut pred = vec![NONE; n];
    let mut dist = vec![f64::INFINITY; n];
    dist[source] = 0.0;
    for _ in 1..n {
        let mut updated = false;
        for i in 0..n {
            r.mem.st.tick()?;
            for (j, _, c) in p.out_w(i, w) {
                let j = j.index();
                if dist[i] + c < dist[j] {
                    dist[j] = dist[i] + c;
                    pred[j] = i;
                    updated = true;
                }
            }
        }
        if !updated {
            break;
        }
    }
    for i in 0..n {
        r.mem.st.tick()?;
        for (start, _, c) in p.out_w(i, w) {
            let start = start.index();
            let improves = dist[i] + c < dist[start];
            if !improves {
                continue;
            }
            // Back along the predecessors, to `start` or to a node met
            // twice.
            let mut path = Vec::new();
            let mut visited = vec![false; n];
            let mut node = start;
            loop {
                // Without a predecessor: a cycle of one node.
                let ancestor = if pred[node] == NONE { node } else { pred[node] };
                if ancestor == start {
                    path.push(ancestor);
                    break;
                }
                if visited[ancestor] {
                    let at = path
                        .iter()
                        .position(|x| *x == ancestor)
                        .expect("a visited node is on the path");
                    path.drain(..at);
                    break;
                }
                path.push(ancestor);
                visited[ancestor] = true;
                node = ancestor;
            }
            path.reverse();
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn find_negative_cycle<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    numeric(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    r.mem.grow(4 * p.node_count() * 16)?;
    let mut rows = PathRows::default();
    let found = petgraph_negative_cycle(p, r, w, s)?;
    trace!("petgraph", "{found:?}");
    if let Some(mut nodes) = found {
        rows.fit(r, nodes.len() + 1)?;
        if let Some(first) = nodes.first().copied() {
            nodes.push(first);
        }
        let (slots, _) = kernels::path_edges(p, w, &nodes);
        let ids: Vec<Value> = nodes.iter().map(|v| id_value(p, *v)).collect();
        let path = kernels::path_value(p, &nodes, &slots);
        r.emit(&mut rows.rows, vec![Value::List(ids.into()), path])?;
    }
    Ok(rows.output())
}

fn run_spfa(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => spfa(p, r))
}

/// A cost for petgraph's functions that mark a missing path with the
/// largest cost: here `Infinity`, since `f64::MAX`, the mark petgraph takes
/// for an `f64`, is a cost like another (rmp #483).
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd)]
struct Cost(f64);

impl std::ops::Add for Cost {
    type Output = Cost;

    fn add(self, other: Cost) -> Cost {
        Cost(self.0 + other.0)
    }
}

impl std::ops::Sub for Cost {
    type Output = Cost;

    fn sub(self, other: Cost) -> Cost {
        Cost(self.0 - other.0)
    }
}

impl petgraph::algo::BoundedMeasure for Cost {
    fn min() -> Cost {
        Cost(f64::NEG_INFINITY)
    }

    fn max() -> Cost {
        Cost(f64::INFINITY)
    }

    fn overflowing_add(self, other: Cost) -> (Cost, bool) {
        let sum = self + other;
        (sum, sum.0.is_infinite())
    }

    fn from_f32(x: f32) -> Cost {
        Cost(f64::from(x))
    }

    fn from_f64(x: f64) -> Cost {
        Cost(x)
    }
}

fn spfa<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    numeric(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let n = p.node_count();
    // petgraph's distances, predecessors, queue, flags and visits, and the
    // tree.
    r.mem.grow(n * 72)?;
    let paths = petgraph::algo::spfa(p, I::new(s), |e| Cost(kernels::cost(p, w, e.id())))
        .map_err(|_| negative_cycle())?;
    trace!(
        "petgraph",
        "{:?} {:?}",
        paths
            .distances
            .iter()
            .map(|d| d.0.min(f64::MAX))
            .collect::<Vec<_>>(),
        paths
            .predecessors
            .iter()
            .map(|x| x.map(|v| v.index()))
            .collect::<Vec<_>>()
    );
    let mut t = Tree::new(n);
    for v in 0..n {
        if let Some(u) = paths.predecessors[v] {
            t.pred[v] = u.index();
            t.slot[v] = kernels::best_slot(p, w, u.index(), v).map_or(NONE, |b| b.0);
            t.dist[v] = paths.distances[v].0;
        }
    }
    t.dist[s] = 0.0;
    t.pred[s] = NONE;
    let mut rows = PathRows::default();
    for v in 0..n {
        rows.tree(p, r, &t, v, None)?;
    }
    Ok(rows.output())
}

fn run_delta(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => delta(p, r))
}

/// The buckets of [`delta`]: nodes by the number of their distance's bucket.
/// A node is listed again each time its distance decreases, so the lists are
/// not bounded by the nodes: what they hold is reserved as they grow.
#[derive(Default)]
struct Buckets {
    lists: BTreeMap<u64, Vec<usize>>,
    /// The entries of all lists.
    entries: usize,
    held: HighWater,
}

impl Buckets {
    /// Bytes of an entry, in a list that doubles as it grows, the old buffer
    /// held during the move, and of a list and its place in the map, whose
    /// nodes are at least 5/11 full.
    const ENTRY: usize = 24;
    const LIST: usize = 112;

    /// The first bucket's number.
    fn first(&self) -> Option<u64> {
        self.lists.first_key_value().map(|(i, _)| *i)
    }

    /// Takes the nodes of bucket `i`, which stay counted until
    /// [`Buckets::dropped`].
    fn remove(&mut self, i: u64) -> Option<Vec<usize>> {
        self.lists.remove(&i)
    }

    /// Counts `len` entries less, those of a list the caller took and no
    /// longer holds.
    fn dropped(&mut self, len: usize) {
        self.entries -= len;
    }

    /// Lists `v` in bucket `i`.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    fn push(&mut self, mem: &mut Mem<'_>, i: u64, v: usize) -> Result<(), Error> {
        self.entries += 1;
        // The new list, and the one the caller holds.
        let lists = self.lists.len() + 2;
        self.held
            .fit(mem, self.entries * Self::ENTRY + lists * Self::LIST)?;
        self.lists.entry(i).or_default().push(v);
        Ok(())
    }
}

/// Delta-stepping from `s` (module documentation).
fn delta<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let delta = r.cfg.float("delta");
    let n = p.node_count();
    // The requests of one phase are at most one per edge entry of the
    // frontier, each block's allocated at its count (rmp #173): one per
    // entry of every row in the run's orientation (both ends of an edge
    // under `UNDIRECTED`).
    let entries: usize = (0..n).map(|v| p.out_degree(v)).sum();
    r.mem
        .grow(n * 24 + entries * size_of::<(usize, f64, usize, usize)>())?;
    let mut t = Tree::new(n);
    t.dist[s] = 0.0;
    // The cast saturates, and past 2^53 consecutive buckets share a value:
    // the order of the buckets still follows the distances, but one bucket
    // may hold distances further apart than `delta` (rmp #412).
    let bucket = |d: f64| (d / delta).floor() as u64;
    let mut buckets = Buckets::default();
    buckets.push(r.mem, 0, s)?;
    let mut settled: Vec<usize> = Vec::new();
    // A relaxation request: target, new distance, predecessor, edge.
    type Request = (usize, f64, usize, usize);
    let requests = |frontier: &[usize], dist: &[f64], light: bool| {
        r.sched.map(|_, range| {
            let lo = frontier.partition_point(|v| *v < range.start);
            let hi = frontier.partition_point(|v| *v < range.end);
            let mut out: Vec<Request> =
                Vec::with_capacity(frontier[lo..hi].iter().map(|v| p.out_degree(*v)).sum());
            for &v in &frontier[lo..hi] {
                for (x, slot, c) in p.out_w(v, w) {
                    if (c <= delta) == light {
                        out.push((x.index(), dist[v] + c, v, slot));
                    }
                }
            }
            out
        })
    };
    while let Some(i) = buckets.first() {
        r.mem.check_now()?;
        settled.clear();
        while let Some(mut frontier) = buckets.remove(i) {
            let listed = frontier.len();
            frontier.sort_unstable();
            frontier.dedup();
            frontier.retain(|v| bucket(t.dist[*v]) == i);
            if frontier.is_empty() {
                buckets.dropped(listed);
                break;
            }
            // A bucket whose number is saturated may take many phases.
            r.mem.check_now()?;
            trace!("light", "{i} {frontier:?}");
            for v in &frontier {
                r.mem.push(&mut settled, *v)?;
            }
            let reqs = requests(&frontier, &t.dist, true)?;
            for (x, d, v, slot) in reqs.into_iter().flatten() {
                if d < t.dist[x] {
                    trace!("relax", "{x} {d:?} {v}");
                    t.dist[x] = d;
                    t.pred[x] = v;
                    t.slot[x] = slot;
                    buckets.push(r.mem, bucket(d), x)?;
                }
            }
            buckets.dropped(listed);
        }
        settled.sort_unstable();
        settled.dedup();
        trace!("heavy", "{i} {settled:?}");
        let reqs = requests(&settled, &t.dist, false)?;
        for (x, d, v, slot) in reqs.into_iter().flatten() {
            if d < t.dist[x] {
                trace!("relax", "{x} {d:?} {v}");
                t.dist[x] = d;
                t.pred[x] = v;
                t.slot[x] = slot;
                buckets.push(r.mem, bucket(d), x)?;
            }
        }
        // Every request lands in the bucket of its own distance, at least
        // `i`. A heavy edge leaves bucket `i` when buckets are `delta`
        // wide; where the bucket number is saturated or rounded it may land
        // in `i` again, and the next round takes `i` once more (Meyer and
        // Sanders, "Delta-stepping: a parallelizable shortest path
        // algorithm", 2003, process the smallest non-empty bucket). Each
        // such round follows a distance that decreased, so the run ends.
    }
    let mut rows = PathRows::default();
    for v in 0..n {
        rows.tree(p, r, &t, v, None)?;
    }
    Ok(rows.output())
}

/// Emits `(source, target, distance)` rows from a source's distance array,
/// reachable targets only, into a block's spool
/// ([`super::sched::Sched::map_spooled`]).
fn emit_distances_block<I: Ix>(
    p: &DiskProjection<I>,
    out: &mut BlockRows,
    s: usize,
    dist: &[f64],
) -> Result<(), Error> {
    let source = id_value(p, s);
    for (t, d) in p.ids().zip(dist) {
        if d.is_finite() {
            out.emit(&[
                source.clone(),
                Value::Int(t.cast_signed()),
                Value::Float(*d),
            ])?;
        }
    }
    p.check()
}

fn run_johnson(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => johnson(p, r))
}

/// Johnson's all-pairs shortest paths (module documentation).
fn johnson<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    numeric(p, w)?;
    let n = p.node_count();
    let (h, changing) = bellman_ford_rounds(p, r, w, &[])?;
    if !changing.is_empty() {
        return Err(negative_cycle());
    }
    let h = h.dist;
    trace!("potential", "{h:?}");
    // Per worker: one source's search; rows spooled per block (design Q5
    // §5.6, `Sched::map_spooled`), no n² matrix.
    r.sched
        .reduce_workers(r.mem, 0, kernels::dijkstra_bytes(n) + n * size_of::<bool>())?;
    let mut rows = OutRows::new();
    let sched = r.sched;
    sched.map_spooled(r.mem, &mut rows, |_, range, out| {
        for s in range {
            let d = reweighted_dijkstra(p, s, &h, w);
            trace!("source", "{s} {d:?}");
            emit_distances_block(p, out, s, &d)?;
        }
        Ok(())
    })?;
    Ok(rows_output(rows))
}

/// Dijkstra from `s` on Johnson's reweighted costs `c(u, x) + h(u) −
/// h(x)` for the step from `u` to `x`, returning the true distances.
pub(super) fn reweighted_dijkstra<I: Ix>(
    p: &DiskProjection<I>,
    s: usize,
    h: &[f64],
    w: bool,
) -> Vec<f64> {
    let n = p.node_count();
    let mut dist = vec![f64::INFINITY; n];
    let mut visited = vec![false; n];
    let mut heap = SearchHeap::new(n);
    dist[s] = 0.0;
    heap.push(MinScored(0.0, s), |_| true);
    while let Some(MinScored(d, u)) = heap.pop() {
        if visited[u] {
            continue;
        }
        visited[u] = true;
        for (x, _, c) in p.out_w(u, w) {
            let x = x.index();
            if visited[x] {
                continue;
            }
            let next = d + (c + h[u] - h[x]);
            if next < dist[x] {
                dist[x] = next;
                heap.push(MinScored(next, x), |e| !visited[e.1] && e.0 == dist[e.1]);
            }
        }
    }
    for (t, d) in dist.iter_mut().enumerate() {
        if d.is_finite() {
            *d = *d + h[t] - h[s];
        }
    }
    dist
}

fn run_floyd(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => floyd(p, r))
}

/// Floyd-Warshall (module documentation, Origins).
fn floyd<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    numeric(p, w)?;
    let n = p.node_count();
    // A negative self-loop is a negative cycle, which petgraph's
    // `floyd_warshall` misses: it sets each node's distance to itself to
    // 0 after loading the edges (`floyd_warshall.rs:284-288`; rmp #71).
    if (0..n).any(|v| p.out_w(v, w).any(|(x, _, c)| x.index() == v && c < 0.0)) {
        return Err(negative_cycle());
    }
    // The distance from `i` to `j` at `i * n + j`; infinite where no path is
    // known. petgraph's sentinel is `f64::MAX`, which is also a cost, and
    // from which a large negative cost makes a finite distance (rmp #483).
    let mut dist = r.mem.vec(n.saturating_mul(n), f64::INFINITY)?;
    for v in 0..n {
        r.mem.st.tick()?;
        for (x, _, c) in p.out_w(v, w) {
            let d = &mut dist[v * n + x.index()];
            if *d > c {
                *d = c;
            }
        }
    }
    for v in 0..n {
        dist[v * n + v] = 0.0;
    }
    for k in 0..n {
        for i in 0..n {
            r.mem.st.tick()?;
            for j in 0..n {
                // Read again for each `j`: on a negative cycle, row `k` and
                // column `k` change during their own pass.
                let through = dist[i * n + k] + dist[k * n + j];
                if dist[i * n + j] > through && through > f64::NEG_INFINITY {
                    dist[i * n + j] = through;
                }
            }
        }
    }
    if (0..n).any(|v| dist[v * n + v] < 0.0) {
        return Err(negative_cycle());
    }
    trace!("petgraph", "{} pairs", dist.len());
    let mut rows = OutRows::new();
    for s in 0..n {
        for t in 0..n {
            r.mem.st.tick()?;
            let x = dist[s * n + t];
            if x < f64::INFINITY {
                r.emit(
                    &mut rows,
                    vec![id_value(p, s), id_value(p, t), Value::Float(x)],
                )?;
            }
        }
    }
    Ok(rows_output(rows))
}

fn run_seidel(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => seidel(p, r))
}

/// Seidel's all-pairs shortest path lengths per connected component
/// (module documentation).
fn seidel<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let mut comp = r.mem.vec(n, NONE)?;
    // The lists of members and the headers of the matrices, their growth
    // included.
    r.mem.grow(n.saturating_mul(160))?;
    let mut components: Vec<Vec<usize>> = Vec::new();
    for s in 0..n {
        if comp[s] != NONE {
            continue;
        }
        let c = components.len();
        comp[s] = c;
        let mut members = vec![s];
        let mut at = 0;
        while at < members.len() {
            let v = members[at];
            at += 1;
            for (x, _) in p.out(v) {
                if comp[x.index()] == NONE {
                    comp[x.index()] = c;
                    members.push(x.index());
                }
            }
        }
        members.sort_unstable();
        components.push(members);
    }
    // One matrix per component, in place of a map of pairs.
    let mut dist: Vec<DMatrix<u64>> = Vec::with_capacity(components.len());
    for members in &components {
        let k = members.len();
        // Of the matrices of [`apd`], those that one level of its recursion
        // holds; each level reserves the one it passes on.
        r.mem.grow(matrix_bytes(k).saturating_mul(4))?;
        r.mem.check_now()?;
        let local = |v: usize| members.binary_search(&v).expect("a member");
        let mut a = DMatrix::<u64>::zeros(k, k);
        for (i, v) in members.iter().enumerate() {
            for (x, _) in p.out(*v) {
                let j = local(x.index());
                if i != j {
                    a[(i, j)] = 1;
                    a[(j, i)] = 1;
                }
            }
        }
        trace!("component", "{members:?}");
        dist.push(apd(r.mem, a)?);
    }
    let mut rows = OutRows::new();
    for s in 0..n {
        let (members, d) = (&components[comp[s]], &dist[comp[s]]);
        let i = members.binary_search(&s).expect("a member");
        for (j, t) in members.iter().enumerate() {
            r.mem.st.tick()?;
            r.emit(
                &mut rows,
                vec![
                    id_value(p, s),
                    id_value(p, *t),
                    Value::Float(d[(i, j)] as f64),
                ],
            )?;
        }
    }
    Ok(rows_output(rows))
}

/// The bytes of a square matrix of [`apd`] with `k` rows.
fn matrix_bytes(k: usize) -> usize {
    k.saturating_mul(k).saturating_mul(size_of::<u64>())
}

/// graphalgs's `apd` (module documentation): the distance matrix of the
/// connected graph with 0/1 adjacency matrix `a`. The recursion is as deep
/// as the logarithm of the graph's diameter, and each level keeps its `A`,
/// so each reserves one matrix; the other matrices of a level never exceed
/// the three that the caller reserves beside its own (rmp #416).
///
/// # Errors
///
/// As [`Mem::grow`]; 25N14 once the statement is stopped.
#[allow(non_snake_case, reason = "the names of Seidel's paper and graphalgs")]
fn apd(mem: &mut Mem<'_>, A: DMatrix<u64>) -> Result<DMatrix<u64>, Error> {
    let n = A.nrows();
    if (0..n).all(|i| (0..n).all(|j| i == j || A[(i, j)] != 0)) {
        trace!("apd", "complete");
        return Ok(A);
    }
    mem.grow(matrix_bytes(n))?;
    mem.check_now()?;
    let Z = &A * &A;
    let mut B = DMatrix::<u64>::zeros(n, n);
    for i in 0..n {
        for j in 0..n {
            if i != j && (A[(i, j)] == 1 || Z[(i, j)] > 0) {
                B[(i, j)] = 1;
            }
        }
    }
    drop(Z);
    let T = apd(mem, B)?;
    let X = &T * &A;
    let degree: Vec<u64> = A.row_iter().map(|row| row.sum()).collect();
    let mut D = DMatrix::<u64>::zeros(n, n);
    for i in 0..n {
        for j in 0..n {
            D[(i, j)] = if X[(i, j)] >= T[(i, j)] * degree[j] {
                2 * T[(i, j)]
            } else {
                2 * T[(i, j)] - 1
            };
        }
    }
    trace!(
        "apd",
        "{:?}",
        (0..n)
            .map(|i| (0..n).map(|j| D[(i, j)]).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    );
    Ok(D)
}

fn run_all_pairs(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => all_pairs(p, r))
}

/// All-pairs shortest distances: one search per source, sources by
/// blocks (module documentation).
fn all_pairs<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let n = p.node_count();
    // Per worker: one source's search; rows spooled per block (design Q5
    // §5.6, `Sched::map_spooled`), no n² matrix.
    let search = if w {
        kernels::dijkstra_bytes(n)
    } else {
        bfs_bytes(n)
    };
    r.sched.reduce_workers(r.mem, 0, search)?;
    let mut rows = OutRows::new();
    let sched = r.sched;
    sched.map_spooled(r.mem, &mut rows, |_, range, out| {
        for s in range {
            let mut tree = if w {
                kernels::dijkstra(p, s, w, None)
            } else {
                bfs_tree(p, s, true)
            };
            trace!("source", "{s} {:?}", tree.dist);
            if !w {
                // GDS's unweighted form (multi-source BFS) has no row from
                // a node to itself; its weighted form has (measured, rmp
                // #64).
                tree.dist[s] = f64::INFINITY;
            }
            emit_distances_block(p, out, s, &tree.dist)?;
        }
        Ok(())
    })?;
    Ok(rows_output(rows))
}

fn run_all_shortest_between(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => all_shortest_between(p, r))
}

/// Every shortest path from the source to the target: Dijkstra's
/// distances, then the predecessors `u` of each node `v` with `d(u) +
/// c(u, v) = d(v)`, the cheapest edge of each pair, as NetworkX's
/// `all_shortest_paths` builds them (`shortest_paths/generic.py`,
/// `_build_paths_from_predecessors`; BSD-3-Clause, method only); paths
/// are enumerated from the target back, with an explicit stack. As there, a
/// node already on the path is passed over: a cycle of cost 0 leads back to
/// it, and the stack would grow without end (rmp #416).
fn all_shortest_between<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let t = key_node(p, r, "targetNode")?;
    let n = p.node_count();
    r.mem.grow(kernels::dijkstra_bytes(n))?;
    let tree = kernels::dijkstra(p, s, w, None);
    let mut rows = PathRows::default();
    if tree.dist[t].is_infinite() {
        return Ok(rows.output());
    }
    // Depth-first from the target: per node of the path, where its
    // predecessors start in `preds` and the next one to take. Every list
    // grows through `Mem`.
    let mut on_path = r.mem.vec(n, false)?;
    let mut nodes: Vec<usize> = Vec::new();
    let mut slots: Vec<usize> = Vec::new();
    let mut preds: Vec<(usize, usize)> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut entering: Vec<Entering> = Vec::new();
    r.mem.push(&mut nodes, t)?;
    on_path[t] = true;
    shortest_preds(p, r.mem, w, &tree, t, &mut entering, &mut preds)?;
    r.mem.push(&mut stack, (0, 0))?;
    loop {
        // The number of paths may be exponential in the depth (rmp #417).
        r.mem.st.tick()?;
        let v = *nodes.last().expect("a node");
        let next = if v == s {
            rows.fit(r, nodes.len())?;
            let mut ns = nodes.clone();
            let mut ss = slots.clone();
            ns.reverse();
            ss.reverse();
            trace!("path", "{ns:?}");
            let costs = tree.costs(&ns);
            rows.push(p, r, (&ns, &ss, &costs), None)?;
            None
        } else {
            let (_, at) = stack.last_mut().expect("the node's predecessors");
            *at += 1;
            preds.get(*at - 1).copied()
        };
        match next {
            Some((u, _)) if on_path[u] => {}
            Some((u, slot)) => {
                r.mem.push(&mut nodes, u)?;
                r.mem.push(&mut slots, slot)?;
                on_path[u] = true;
                let from = preds.len();
                r.mem.push(&mut stack, (from, from))?;
                if u != s {
                    shortest_preds(p, r.mem, w, &tree, u, &mut entering, &mut preds)?;
                }
            }
            None => {
                let (from, _) = stack.pop().expect("the node's predecessors");
                preds.truncate(from);
                nodes.pop();
                slots.pop();
                on_path[v] = false;
                if nodes.is_empty() {
                    break;
                }
            }
        }
    }
    Ok(rows.output())
}

/// An incoming edge of a node in [`shortest_preds`]: its other node, its
/// place among the node's incoming edges, the edge and its cost.
type Entering = (usize, usize, usize, f64);

/// Appends to `out` the predecessors `(u, edge)` of `v` on the shortest
/// paths of `tree`, by index, each with its cheapest edge, the first of equal
/// ones. `entering` is a buffer kept between the calls.
///
/// # Errors
///
/// As [`Mem::grow`].
fn shortest_preds<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    w: bool,
    tree: &Tree,
    v: usize,
    entering: &mut Vec<Entering>,
    out: &mut Vec<(usize, usize)>,
) -> Result<(), Error> {
    entering.clear();
    for (u, slot, c) in p.inc_w(v, w) {
        let u = u.index();
        if u != v && tree.dist[u].is_finite() {
            let at = entering.len();
            mem.push(entering, (u, at, slot, c))?;
        }
    }
    entering.sort_unstable_by(|a, b| {
        // No cost is NaN ([`non_negative`]).
        let by_cost = a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal);
        a.0.cmp(&b.0).then(by_cost).then(a.1.cmp(&b.1))
    });
    entering.dedup_by_key(|x| x.0);
    entering.retain(|(u, _, _, c)| tree.dist[*u] + c == tree.dist[v]);
    for &(u, _, slot, _) in &*entering {
        mem.push(out, (u, slot))?;
    }
    trace!(
        "preds",
        "{v} {:?}",
        entering.iter().map(|x| x.0).collect::<Vec<_>>()
    );
    Ok(())
}

fn run_yens(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => yens_entry(p, r))
}

/// A route of [`yens`]: its edges, nodes, cost and spur index.
#[derive(Debug, Clone)]
struct Route {
    nodes: Vec<usize>,
    slots: Vec<usize>,
    cost: f64,
    spur: usize,
}

impl Route {
    /// The heap bytes of the route's lists.
    fn heap_bytes(&self) -> usize {
        (self.nodes.capacity() + self.slots.capacity()) * size_of::<usize>()
    }

    fn key(&self) -> (f64, usize, &[usize]) {
        (self.cost, self.nodes.len(), &self.slots)
    }
}

impl PartialEq for Route {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for Route {}

impl PartialOrd for Route {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Route {
    /// pathfinding's order (cost, then length), then the edges, so that
    /// equal candidates pop in one order.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let (a, b) = (self.key(), other.key());
        a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2))
    }
}

fn yens_entry<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let t = key_node(p, r, "targetNode")?;
    let k = usize::try_from(r.cfg.int("k")).unwrap_or(usize::MAX);
    let routes = yens(p, r, w, s, t, k)?;
    let mut rows = PathRows::default();
    for route in routes {
        r.mem.st.tick()?;
        rows.fit(r, route.nodes.len())?;
        let costs = costs_along(p, w, &route.slots);
        rows.push(p, r, (&route.nodes, &route.slots, &costs), None)?;
    }
    Ok(rows.output())
}

/// Bytes of the spur routes that a wave of [`yens`] may hold before they are
/// merged, beside one route per worker.
const WAVE_BYTES: usize = 1 << 20;

/// Bytes of one list in the set of the routes seen, its elements aside, and
/// of one edge in a set of removed edges: a node of a `BTreeSet` is at least
/// 5/11 full.
const VISITED_ENTRY: usize = 96;
const REMOVED_ENTRY: usize = 32;

/// Yen's `k` shortest paths from `s` to `t` (module documentation).
///
/// Memory: a wave of spur routes is reserved at its bound, `n` nodes and
/// edges each; a route, its entry in `visited` and its place in `candidates`
/// and `routes` are reserved when it is kept, whatever `k` is.
fn yens<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    w: bool,
    s: usize,
    t: usize,
    k: usize,
) -> Result<Vec<Route>, Error> {
    let n = p.node_count();
    // The largest route, and how many of them a wave holds.
    let route_bytes = 2 * n * size_of::<usize>() + size_of::<Option<Route>>();
    let wave = (WAVE_BYTES / route_bytes).min(n);
    r.sched.reduce_workers(
        r.mem,
        // The first search, the root costs of a round, and a wave.
        kernels::dijkstra_bytes(n) + 2 * n * size_of::<usize>() + wave * route_bytes,
        // One search and its removed nodes, its walk (two lists that double
        // as they grow) and its route.
        kernels::dijkstra_bytes(n) + n + 4 * n * size_of::<usize>() + route_bytes,
    )?;
    let workers = r.sched.worker_count();
    let wave = wave.max(workers);
    let first = kernels::dijkstra(p, s, w, Some(t));
    let Some((nodes, slots)) = first.walk(t) else {
        return Ok(Vec::new());
    };
    let route = Route {
        cost: first.dist[t],
        nodes,
        slots,
        spur: 0,
    };
    // Each worker's set of removed edges has at most one edge per accepted
    // route.
    let removed_bytes = workers * REMOVED_ENTRY;
    let mut routes: Vec<Route> = Vec::new();
    r.mem.grow(route.heap_bytes() + removed_bytes)?;
    r.mem.push(&mut routes, route)?;
    let mut visited: BTreeSet<Vec<usize>> = BTreeSet::new();
    let mut candidates: BinaryHeap<std::cmp::Reverse<Route>> = BinaryHeap::new();
    for ki in 0..k.saturating_sub(1) {
        if routes.len() <= ki || routes.len() == k {
            break;
        }
        r.mem.check_now()?;
        let previous = &routes[ki];
        let mut root_costs = Vec::with_capacity(previous.slots.len() + 1);
        root_costs.push(0.0);
        for slot in &previous.slots {
            let c = root_costs[root_costs.len() - 1] + kernels::cost(p, w, *slot);
            root_costs.push(c);
        }
        let last = previous.nodes.len() - 1;
        trace!("round", "{ki} spurs {}..{last}", previous.spur);
        // The route that leaves `previous` at position `i`, if any.
        let spur_route = |i: usize| -> Option<Route> {
            let spur_node = previous.nodes[i];
            let root_nodes = &previous.nodes[..i];
            let root_slots = &previous.slots[..i];
            // The removed edges: at most one per route found, not a flag
            // per edge (design Q5 §5.6).
            let mut removed_edges: BTreeSet<usize> = BTreeSet::new();
            for route in &routes {
                if route.slots.len() > i
                    && route.nodes[..i] == *root_nodes
                    && route.slots[..i] == *root_slots
                    && route.nodes[i] == spur_node
                {
                    removed_edges.insert(route.slots[i]);
                }
            }
            let mut removed_nodes = vec![false; n];
            for v in root_nodes {
                removed_nodes[*v] = true;
            }
            let tree = filtered_dijkstra(p, w, spur_node, t, &removed_nodes, &removed_edges);
            let (spur_nodes, spur_slots) = tree.walk(t)?;
            // Allocated at their length: they may be kept.
            let mut nodes = Vec::with_capacity(i + spur_nodes.len());
            nodes.extend_from_slice(root_nodes);
            nodes.extend(spur_nodes);
            let mut slots = Vec::with_capacity(i + spur_slots.len());
            slots.extend_from_slice(root_slots);
            slots.extend(spur_slots);
            Some(Route {
                cost: root_costs[i] + tree.dist[t],
                nodes,
                slots,
                spur: i,
            })
        };
        // The spur positions, in order, by waves.
        let mut from = previous.spur;
        while from < last {
            let count = wave.min(last - from);
            let found = r.sched.resized(count).map(|_, range| {
                range
                    .map(|at| spur_route(from + at))
                    .collect::<Vec<Option<Route>>>()
            })?;
            from += count;
            for route in found.into_iter().flatten().flatten() {
                if visited.contains(&route.slots) {
                    continue;
                }
                trace!(
                    "candidate",
                    "{:?} {:?} {}", route.cost, route.nodes, route.spur
                );
                r.mem.grow(
                    route.heap_bytes() + route.slots.len() * size_of::<usize>() + VISITED_ENTRY,
                )?;
                visited.insert(route.slots.clone());
                r.mem.push_heap(&mut candidates, std::cmp::Reverse(route))?;
            }
        }
        if let Some(std::cmp::Reverse(route)) = candidates.pop() {
            let c = route.cost;
            trace!("accept", "{c:?} {:?}", route.nodes);
            r.mem.grow(removed_bytes)?;
            r.mem.push(&mut routes, route)?;
            while routes.len() < k {
                match candidates.peek() {
                    Some(std::cmp::Reverse(next)) if next.cost == c => {
                        let std::cmp::Reverse(next) = candidates.pop().expect("peeked");
                        trace!("accept", "{c:?} {:?}", next.nodes);
                        r.mem.grow(removed_bytes)?;
                        r.mem.push(&mut routes, next)?;
                    }
                    _ => break,
                }
            }
        }
    }
    // No two routes are equal, and the stable sort needs a buffer.
    routes.sort_unstable();
    routes.truncate(k);
    Ok(routes)
}

/// Dijkstra from `s` to `t` without the removed nodes and edges.
pub(super) fn filtered_dijkstra<I: Ix>(
    p: &DiskProjection<I>,
    w: bool,
    s: usize,
    t: usize,
    removed_nodes: &[bool],
    removed_edges: &BTreeSet<usize>,
) -> Tree {
    let cost = |slot: usize, c: f64| {
        if removed_edges.contains(&slot) {
            f64::INFINITY
        } else {
            c
        }
    };
    let n = p.node_count();
    let mut tree = Tree::new(n);
    let mut visited = removed_nodes.to_vec();
    let mut heap = SearchHeap::new(n);
    tree.dist[s] = 0.0;
    heap.push(MinScored(0.0, s), |_| true);
    while let Some(MinScored(d, u)) = heap.pop() {
        if visited[u] {
            continue;
        }
        if u == t {
            break;
        }
        visited[u] = true;
        for (x, slot, c) in p.out_w(u, w) {
            let x = x.index();
            if visited[x] {
                continue;
            }
            let next = d + cost(slot, c);
            if next < tree.dist[x] {
                tree.dist[x] = next;
                tree.pred[x] = u;
                tree.slot[x] = slot;
                heap.push(MinScored(next, x), |e| {
                    !visited[e.1] && e.0 == tree.dist[e.1]
                });
            }
        }
    }
    tree
}

fn run_k_shortest(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => k_shortest(p, r))
}

fn k_shortest<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    non_negative(p, w)?;
    let s = key_node(p, r, "sourceNode")?;
    let goal = match r.cfg.get("targetNode") {
        Value::Null => None,
        v => Some(node_index(p, v, "targetNode")?),
    };
    let k = usize::try_from(r.cfg.int("k")).unwrap_or(usize::MAX);
    let d = k_shortest_costs(p, r, s, goal, k, w)?;
    let pairs = || d.iter().enumerate().filter_map(|(v, c)| c.map(|c| (v, c)));
    trace!("petgraph", "{:?}", pairs().collect::<Vec<_>>());
    let mut rows = OutRows::new();
    for (v, c) in pairs() {
        r.emit(&mut rows, vec![id_value(p, v), Value::Float(c)])?;
    }
    Ok(rows_output(rows))
}

/// A heap entry of [`k_shortest_costs`] and [`petgraph_astar`]: petgraph's `MinScored` (0.8.3
/// `src/scored.rs`, MIT, licence text in [`super::projection`]): the
/// smallest score first, equal scores equal, NaN last.
#[derive(Debug, Clone, Copy)]
struct KMin<K, I>(K, I);

impl<K: PartialOrd, I> PartialEq for KMin<K, I> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl<K: PartialOrd, I> Eq for KMin<K, I> {}

impl<K: PartialOrd, I> PartialOrd for KMin<K, I> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<K: PartialOrd, I> Ord for KMin<K, I> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let (a, b) = (&self.0, &other.0);
        // Not equal to itself: NaN, or a tuple that holds one.
        let nan = |x: &K| x.partial_cmp(x) != Some(Ordering::Equal);
        if a == b {
            Ordering::Equal
        } else if a < b {
            Ordering::Greater
        } else if a > b {
            Ordering::Less
        } else if nan(a) && nan(b) {
            Ordering::Equal
        } else if nan(a) {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    }
}

/// The cost of the `k`-th shortest walk from `s` to each node, `None`
/// where fewer than `k` exist (or after `goal`'s `k`-th, which stops the
/// search). Ported from petgraph 0.8.3 `src/algo/k_shortest_path.rs`
/// (`k_shortest_path`; MIT, licence text in [`super::projection`]; rmp
/// #175): the same heap, pushes and pops, so the same costs. Modified: the
/// heap grows through [`super::mem::Mem::push_heap`], each growth reserved first,
/// because its length depends on the data (at most one entry per edge
/// entry of each of the first `k` visits of every node); dense arrays
/// instead of petgraph's map.
///
/// PERF (rmp #224): without `goal`, no entry is pushed for a node already
/// visited `k` times, nor one whose score is at or above the `k`-th
/// smallest score already pushed for its node (kept per node, `k` floats,
/// when they fit the memory). Such an entry is never among its node's `k`
/// first visits, or ties one of them: popped later, it only counts a
/// visit past `k` (`continue`). So the scores are those of the unpruned
/// search, which petgraph's order of equal scores cannot change either:
/// a node's `k`-th score is the `k`-th smallest of the scores pushed for
/// it, and the scores it pushes are those of its `k` smallest. On the kgs dev prefix (k = 3)
/// the unpruned heap passed 2^24 entries (a 512 MiB growth refused at a
/// 1 GiB cap, rmp #128 FINDING 1945). With `goal` the search stops at
/// `goal`'s `k`-th visit, and which nodes of that score were visited
/// before depends on the heap's order of equal scores, so nothing is
/// pruned and the heap stays petgraph's.
fn k_shortest_costs<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    s: usize,
    goal: Option<usize>,
    k: usize,
    w: bool,
) -> Result<Vec<Option<f64>>, Error> {
    use petgraph::visit::IntoEdges;
    let n = p.node_count();
    r.mem
        .grow(n * (size_of::<usize>() + size_of::<Option<f64>>()))?;
    let mut counter = vec![0usize; n];
    let mut scores: Vec<Option<f64>> = vec![None; n];
    // Without `goal`: the `k` smallest scores pushed for each node so far,
    // ascending (`pushed[v * k ..][.. filled[v]]`), when they fit the
    // memory; an entry at or above a node's `k`-th is not pushed.
    let bound = goal.is_none()
        && k.checked_mul(n)
            .and_then(|x| x.checked_mul(size_of::<f64>()))
            .and_then(|x| x.checked_add(n * size_of::<usize>()))
            .is_some_and(|b| r.mem.fits(b));
    let (mut pushed, mut filled) = if bound {
        r.mem
            .grow(k * n * size_of::<f64>() + n * size_of::<usize>())?;
        (vec![0.0f64; k * n], vec![0usize; n])
    } else {
        (Vec::new(), Vec::new())
    };
    // Whether an entry of `score` for `t` is pushed, recording it.
    let mut admit = |t: usize, score: f64| -> bool {
        if !bound {
            return true;
        }
        let top = &mut pushed[t * k..(t + 1) * k];
        let f = filled[t];
        if f == k && score >= top[k - 1] {
            return false;
        }
        // Inserted in order; when full, the largest is dropped.
        let mut i = f.min(k - 1);
        while i > 0 && top[i - 1] > score {
            top[i] = top[i - 1];
            i -= 1;
        }
        top[i] = score;
        if f < k {
            filled[t] += 1;
        }
        true
    };
    let mut visit_next = BinaryHeap::new();
    admit(s, 0.0);
    r.mem.push_heap(&mut visit_next, KMin(0.0, I::new(s)))?;
    while let Some(KMin(node_score, node)) = visit_next.pop() {
        r.mem.st.tick()?;
        let v = node.index();
        counter[v] += 1;
        let current = counter[v];
        if current > k {
            continue;
        }
        if current == k {
            scores[v] = Some(node_score);
        }
        if goal == Some(v) && current == k {
            break;
        }
        for edge in p.edges(node) {
            let t = edge.target().index();
            if goal.is_none() && counter[t] >= k {
                continue;
            }
            let score = node_score + kernels::cost(p, w, edge.id());
            if !admit(t, score) {
                continue;
            }
            r.mem
                .push_heap(&mut visit_next, KMin(score, edge.target()))?;
        }
    }
    Ok(scores)
}

fn run_all_simple(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => all_simple(p, r))
}

/// A direction of MAGE's `PathFinder` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelDir {
    None,
    Any,
    Incoming,
    Outgoing,
    Both,
}

/// MAGE's `algo.all_simple_paths` (module documentation).
fn all_simple<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let start = node_index(p, &r.args[0], "start_node")?;
    let end = node_index(p, &r.args[1], "end_node")?;
    reserve_names(r.mem, &r.args[2])?;
    let names: Vec<String> = match &r.args[2] {
        Value::List(l) => l
            .iter()
            .map(|x| match x {
                Value::String(s) => Ok(s.to_string()),
                _ => Err(Error::new(
                    codes::C22G03,
                    "invalid value type: relationship_types must be a list of strings",
                )),
            })
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(Error::new(
                codes::C22G03,
                "invalid value type: relationship_types must be a list of strings",
            ));
        }
    };
    let Value::Int(max_length) = r.args[3] else {
        return Err(Error::new(
            codes::C22G03,
            "invalid value type: max_length must be an integer",
        ));
    };
    // `UpdateRelationshipDirection`.
    let (mut any_in, mut any_out, mut all_in, mut all_out) = (false, false, false, false);
    let mut dirs: Vec<(Option<u64>, RelDir)> = Vec::new();
    if names.is_empty() {
        any_in = true;
        any_out = true;
    } else {
        let (mut in_rel, mut out_rel) = (false, false);
        for t in &names {
            let starts = t.starts_with('<');
            let ends = t.ends_with('>');
            if t.len() == 1 {
                if starts {
                    any_in = true;
                    in_rel = true;
                } else if ends {
                    any_out = true;
                    out_rel = true;
                } else {
                    dirs.push((r.token(TokenKind::EdgeType, t), RelDir::Any));
                    in_rel = true;
                    out_rel = true;
                }
                continue;
            }
            let (name, dir) = match (starts, ends) {
                (true, true) => (&t[1..t.len() - 1], RelDir::Both),
                (true, false) => (&t[1..], RelDir::Incoming),
                (false, true) => (&t[..t.len() - 1], RelDir::Outgoing),
                (false, false) => (&t[..], RelDir::Any),
            };
            match dir {
                RelDir::Incoming => in_rel = true,
                RelDir::Outgoing => out_rel = true,
                _ => {
                    in_rel = true;
                    out_rel = true;
                }
            }
            dirs.push((r.token(TokenKind::EdgeType, name), dir));
        }
        if !in_rel {
            all_out = true;
        } else if !out_rel {
            all_in = true;
        }
    }
    let direction = |ty: u64| {
        dirs.iter()
            .rev()
            .find(|(t, _)| *t == Some(ty))
            .map_or(RelDir::None, |(_, d)| *d)
    };
    // Appends to `out` the edges `DFS` follows from `v`: incoming then
    // outgoing. `seen` is a buffer kept between the calls.
    let follow = |mem: &mut Mem<'_>,
                  v: usize,
                  visited: &[bool],
                  seen: &mut Vec<usize>,
                  out: &mut Vec<(usize, usize)>|
     -> Result<(), Error> {
        seen.clear();
        for (outgoing, active) in [(false, !all_out), (true, !all_in)] {
            if !active {
                continue;
            }
            let always = if outgoing { any_out } else { any_in };
            let adj = if outgoing { p.out(v) } else { p.inc(v) };
            for (x, slot) in adj {
                let x = x.index();
                if visited[x] {
                    continue;
                }
                let wanted = direction(p.edge_type(slot));
                let current = if outgoing {
                    RelDir::Outgoing
                } else {
                    RelDir::Incoming
                };
                if always || wanted == RelDir::Any || wanted == current {
                    mem.push(out, (x, slot))?;
                } else if wanted == RelDir::Both {
                    if outgoing && seen.contains(&x) {
                        mem.push(out, (x, slot))?;
                    } else if !outgoing {
                        mem.push(seen, x)?;
                    }
                }
            }
        }
        Ok(())
    };
    let mut visited = r.mem.vec(p.node_count(), false)?;
    let mut rows = OutRows::new();
    let mut row = HighWater::default();
    let mut nodes: Vec<usize> = Vec::new();
    let mut slots: Vec<usize> = Vec::new();
    // Per node of the path: where the edges it follows start in `edges`, and
    // the next one to take. They hold the edges of every node of the path,
    // so each growth is reserved first (rmp #416).
    let mut frames: Vec<(usize, usize)> = Vec::new();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut seen: Vec<usize> = Vec::new();
    r.mem.push(&mut nodes, start)?;
    loop {
        // Enter the last node of the path (MAGE `DFS`).
        let v = *nodes.last().expect("a node");
        trace!(
            "enter",
            "{:?}",
            nodes
                .iter()
                .zip(slots.iter().map(|x| Some(p.edge_id(*x))).chain([None]))
                .flat_map(|(n, e)| [Some(*n as u64), e])
                .flatten()
                .collect::<Vec<_>>()
        );
        let from = edges.len();
        if v == end {
            trace!("emit", "");
            row.fit(r.mem, path_value_bytes(nodes.len()))?;
            let path = kernels::path_value(p, &nodes, &slots);
            r.emit(&mut rows, vec![path])?;
        } else if slots.len() as i64 != max_length {
            visited[v] = true;
            r.mem.check_now()?;
            follow(r.mem, v, &visited, &mut seen, &mut edges)?;
        }
        r.mem.push(&mut frames, (from, from))?;
        loop {
            let Some((from, at)) = frames.last_mut() else {
                return Ok(rows_output(rows));
            };
            if let Some(&(x, slot)) = edges.get(*at) {
                *at += 1;
                r.mem.push(&mut nodes, x)?;
                r.mem.push(&mut slots, slot)?;
                break;
            }
            edges.truncate(*from);
            frames.pop();
            let left = nodes.pop().expect("a node");
            visited[left] = false;
            if slots.pop().is_none() {
                return Ok(rows_output(rows));
            }
        }
    }
}

fn run_longest_path(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => longest_path(p, r))
}

/// The longest path to every node of the DAG part of the projection
/// (module documentation): level by level, each node takes the largest
/// `d(u) + c(u, v)` over its incoming edges (the first of equal ones).
/// A node in no level (on or after a cycle) that a levelled node points
/// to also gets the largest such distance over its levelled
/// predecessors: GDS relaxes every edge out of a processed node,
/// whatever its target (`DagLongestPath.java` `longestPathTraverse`;
/// measured on `zipf60`, rmp #64).
fn longest_path<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let w = weighted(r);
    numeric(p, w)?;
    let levels = kernels::levels(p, r.sched, r.mem)?;
    let n = p.node_count();
    // The tree, the results of a level (32 bytes per node) and two flags.
    r.mem.grow(n * 58)?;
    let mut t = Tree::new(n);
    for level in &levels {
        let dist = &t.dist;
        let parts = r.sched.map(|_, range| {
            let lo = level.partition_point(|v| *v < range.start);
            let hi = level.partition_point(|v| *v < range.end);
            level[lo..hi]
                .iter()
                .map(|&v| {
                    let mut best = (0.0, NONE, NONE);
                    for (u, slot, x) in p.inc_w(v, w) {
                        let c = dist[u.index()] + x;
                        if best.1 == NONE || c > best.0 {
                            best = (c, u.index(), slot);
                        }
                    }
                    (v, best)
                })
                .collect::<Vec<_>>()
        })?;
        for (v, (d, u, slot)) in parts.into_iter().flatten() {
            trace!(
                "settle",
                "{v} {d:?} {}",
                if u == NONE { -1 } else { u as i64 }
            );
            t.dist[v] = d;
            t.pred[v] = u;
            t.slot[v] = slot;
        }
    }
    let mut in_dag = vec![false; n];
    for v in levels.iter().flatten() {
        in_dag[*v] = true;
    }
    let mut reached = in_dag.clone();
    for v in (0..n).filter(|v| !in_dag[*v]) {
        let mut best = (0.0, NONE, NONE);
        for (u, slot, x) in p.inc_w(v, w) {
            if in_dag[u.index()] {
                let c = t.dist[u.index()] + x;
                if best.1 == NONE || c > best.0 {
                    best = (c, u.index(), slot);
                }
            }
        }
        if best.1 != NONE {
            (t.dist[v], t.pred[v], t.slot[v]) = best;
            reached[v] = true;
        }
    }
    let mut rows = PathRows::default();
    for v in (0..n).filter(|v| reached[*v]) {
        rows.fit(r, path_len(&t, v))?;
        // An edge of cost `Infinity` makes a longest path, unlike a
        // shortest one.
        if let Some((nodes, slots)) = t.trail(v) {
            let costs = t.costs(&nodes);
            rows.push(p, r, (&nodes, &slots, &costs), None)?;
        }
    }
    Ok(rows.output())
}

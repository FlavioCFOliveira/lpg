//! The traversal and ordering family (rmp #64): ALG-001 breadth-first
//! search, ALG-002 depth-first search, ALG-003 neighbourhood at hop,
//! ALG-004 path expansion and reachable subgraph, ALG-006 random walk,
//! ALG-007 topological sort, ALG-008 ancestors and descendants, ALG-009
//! reachability test, ALG-011 dominators.
//!
//! * **001, 002** follow GDS 2026.09.0's visit order
//!   ([`super::kernels::bfs`], [`super::kernels::dfs`]). GDS's `path`
//!   column joins consecutive visited nodes by virtual `NEXT`
//!   relationships, which no stored edge backs; lpg's path values hold
//!   stored edges only, so the column is null (rmp #64 open point).
//! * **003** ports MAGE @ `c72636014a8b`
//!   `cpp/neighbors_module/algorithm/neighbors.cpp` (`AtHop`, `ByHop`,
//!   `DetermineDirection`): levels of new nodes reached through edges of
//!   the given types and directions (`<T` incoming, `T>` outgoing, `T`
//!   both, an empty list every type both ways). Nodes of a level are
//!   returned in index order (MAGE's are in hash-set order).
//! * **004** ports MAGE `cpp/path_module/algorithm/path.cpp` (`PathHelper`
//!   label and relationship filters, `PathExpand::DFS`,
//!   `PathSubgraph::BFS`), with its rules kept as they are, including
//!   the duplicate node `subgraph_nodes` returns for a `<T>` match.
//! * **006** follows GDS's random walk (node2vec-biased, studied in GDS
//!   `traversal/RandomWalk*.java`): `walksPerNode` walks of `walkLength`
//!   nodes from each start node, a walk ending early at a node without
//!   outgoing edges; a start node without outgoing edges has no walk, as
//!   GDS skips it (`RandomWalkTask.java` `run`). lpg draws each step exactly from the biased
//!   distribution (weight × 1/`returnFactor` back to the previous node,
//!   × 1 to a neighbour of it, × 1/`inOutFactor` otherwise) instead of
//!   GDS's rejection sampling, so its walks differ from GDS's (a parity
//!   entry, TS-25). The start nodes are split into blocks; block *b*
//!   draws from its own generator ([`super::sched::rng`]).
//! * **007** runs Kahn's levels ([`super::kernels::levels`]): nodes in
//!   level order, each level in index order; `maxDistanceFromSource` is
//!   the node's level, the longest path to it in edges, which GDS's
//!   longest-path tasks compute with weight 1.0
//!   (`dag/topologicalsort/TopologicalSort.java` `LongestPathTask`).
//! * **008** is a breadth-first search over incoming (ancestors) or
//!   outgoing (descendants) edges, as MAGE's `graph_util`
//!   (`cpp/graph_util_module/algorithms/ancestors.hpp`); the node itself
//!   is left out even on a cycle, as NetworkX's `ancestors` and
//!   `descendants`, the entry's oracle (`algorithm-entries.md`).
//! * **009** is the breadth-first search of 008, ended at the target;
//!   **011** computes the dominators by iteration over a breadth-first
//!   order ([`immediate_dominators`]). petgraph's functions for both,
//!   `has_path_connecting` and `dominators::simple_fast`, allocate O(E)
//!   inside themselves, which no reservation can follow (rmp #416). 011
//!   computes the dominance frontiers with the rule NetworkX 3.7 applies
//!   (`networkx/algorithms/dominance.py` `dominance_frontiers`; Cooper,
//!   Harvey and Kennedy 2006): for a node with two or more distinct
//!   predecessors, or the root, each reached predecessor climbs the
//!   dominator tree to the node's immediate dominator.
//!
//! **MAGE licence** (Apache-2.0, see `LICENSE-APACHE`; Memgraph Ltd., the
//! files carry no copyright line). The functions below that port MAGE
//! code are modified: they run over the projection, with lpg's errors.

use rand::RngExt;

use super::config::{Def, Key, Ty};
use super::derived::Derived;
use super::kernels::{self, NONE, id_value, node_index};
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, RunCsr, with_projection};
use super::{Arg, ArgDefault, Entry, NODE_WRITE_COLUMNS, OutRows, Output, Run, WriteKind};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::array::Equal;
use crate::types::Value;

const TRAVERSE_COLUMNS: &[&str] = &["sourceNode", "nodeIds", "path"];

const TRAVERSE_KEYS: &[Key] = &[
    Key::new("sourceNode", Ty::Node, Def::Required),
    Key::new("targetNodes", Ty::Nodes, Def::EmptyList),
    Key::new("maxDepth", Ty::Int { min: -1 }, Def::Int(-1)),
];

/// ALG-001: `gds.bfs.stream`.
pub(crate) const BFS: Entry = Entry {
    algs: &[1],
    stream: "gds.bfs.stream",
    keys: TRAVERSE_KEYS,
    parallel: true,
    stream_columns: TRAVERSE_COLUMNS,
    run: run_bfs,
    ..Entry::BASE
};

/// ALG-002: `gds.dfs.stream`.
pub(crate) const DFS: Entry = Entry {
    algs: &[2],
    stream: "gds.dfs.stream",
    keys: TRAVERSE_KEYS,
    stream_columns: TRAVERSE_COLUMNS,
    run: run_dfs,
    ..Entry::BASE
};

const HOP_ARGS: &[Arg] = &[
    Arg::new("node", ArgDefault::Required),
    Arg::new("rel_type", ArgDefault::Required),
    Arg::new("distance", ArgDefault::Required),
];

/// ALG-003: `neighbors.at_hop`.
pub(crate) const AT_HOP: Entry = Entry {
    algs: &[3],
    stream: "neighbors.at_hop",
    stream_columns: &["nodes"],
    run: run_at_hop,
    args: HOP_ARGS,
    edge_types: true,
    ..Entry::BASE
};

/// ALG-003: `neighbors.by_hop`.
pub(crate) const BY_HOP: Entry = Entry {
    algs: &[3],
    stream: "neighbors.by_hop",
    stream_columns: &["nodes"],
    run: run_by_hop,
    args: HOP_ARGS,
    edge_types: true,
    ..Entry::BASE
};

/// ALG-004: `gds.pathExpand.stream`.
pub(crate) const PATH_EXPAND: Entry = Entry {
    algs: &[4],
    stream: "gds.pathExpand.stream",
    keys: &[
        Key::new("start", Ty::Nodes, Def::Required),
        Key::new("relationships", Ty::Names, Def::Required),
        Key::new("labels", Ty::Names, Def::Required),
        Key::new("minHops", Ty::Int { min: i64::MIN }, Def::Required),
        Key::new("maxHops", Ty::Int { min: i64::MIN }, Def::Required),
    ],
    stream_columns: &["result"],
    run: run_expand,
    edge_types: true,
    node_labels: true,
    ..Entry::BASE
};

const SUBGRAPH_KEYS: &[Key] = &[
    Key::new("startNode", Ty::Nodes, Def::Required),
    Key::new("minHops", Ty::Int { min: i64::MIN }, Def::Int(0)),
    Key::new("maxHops", Ty::Int { min: i64::MIN }, Def::Absent),
    Key::new("relationshipFilter", Ty::Names, Def::EmptyList),
    Key::new("labelFilter", Ty::Names, Def::EmptyList),
    Key::new("filterStartNode", Ty::Bool, Def::Bool(true)),
    Key::new("beginSequenceAtStart", Ty::Bool, Def::Bool(true)),
    Key::new("bfs", Ty::Bool, Def::Bool(false)),
];

/// ALG-004: `gds.pathSubgraphNodes.stream`.
pub(crate) const PATH_SUBGRAPH_NODES: Entry = Entry {
    algs: &[4],
    stream: "gds.pathSubgraphNodes.stream",
    keys: SUBGRAPH_KEYS,
    stream_columns: &["nodes"],
    run: run_subgraph_nodes,
    edge_types: true,
    node_labels: true,
    ..Entry::BASE
};

/// ALG-004: `gds.pathSubgraphAll.stream`.
pub(crate) const PATH_SUBGRAPH_ALL: Entry = Entry {
    algs: &[4],
    stream: "gds.pathSubgraphAll.stream",
    keys: SUBGRAPH_KEYS,
    stream_columns: &["nodes", "rels"],
    run: run_subgraph_all,
    edge_types: true,
    node_labels: true,
    ..Entry::BASE
};

const POSITIVE: Ty = Ty::Float {
    min: f64::MIN_POSITIVE,
    max: f64::INFINITY,
    max_open: false,
};

/// ALG-006: `gds.randomWalk.stream`.
pub(crate) const RANDOM_WALK: Entry = Entry {
    algs: &[6],
    stream: "gds.randomWalk.stream",
    keys: &[
        Key::new("sourceNodes", Ty::Nodes, Def::EmptyList),
        Key::new("walkLength", Ty::Int { min: 1 }, Def::Int(80)),
        Key::new("walksPerNode", Ty::Int { min: 1 }, Def::Int(10)),
        Key::new("returnFactor", POSITIVE, Def::Float(1.0)),
        Key::new("inOutFactor", POSITIVE, Def::Float(1.0)),
        Key::new("relationshipWeightProperty", Ty::Str, Def::Absent),
        Key::new("walkBufferSize", Ty::Int { min: 1 }, Def::Int(1000)),
    ],
    parallel: true,
    randomised: true,
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &["nodeIds", "path"],
    run: run_random_walk,
    ..Entry::BASE
};

/// ALG-007: `gds.dag.topologicalSort.stream`.
pub(crate) const TOPOLOGICAL_SORT: Entry = Entry {
    algs: &[7],
    stream: "gds.dag.topologicalSort.stream",
    keys: &[Key::new(
        "computeMaxDistanceFromSource",
        Ty::Bool,
        Def::Bool(false),
    )],
    parallel: true,
    stream_columns: &["nodeId", "maxDistanceFromSource"],
    run: run_topological_sort,
    ..Entry::BASE
};

/// ALG-008: `graph_util.ancestors`.
pub(crate) const ANCESTORS: Entry = Entry {
    algs: &[8],
    stream: "graph_util.ancestors",
    stream_columns: &["ancestors"],
    run: run_ancestors,
    args: &[Arg::new("node", ArgDefault::Required)],
    ..Entry::BASE
};

/// ALG-008: `graph_util.descendants`.
pub(crate) const DESCENDANTS: Entry = Entry {
    algs: &[8],
    stream: "graph_util.descendants",
    stream_columns: &["descendants"],
    run: run_descendants,
    args: &[Arg::new("node", ArgDefault::Required)],
    ..Entry::BASE
};

/// ALG-009: `gds.hasPathConnecting.stream`.
pub(crate) const HAS_PATH: Entry = Entry {
    algs: &[9],
    stream: "gds.hasPathConnecting.stream",
    keys: &[
        Key::new("sourceNode", Ty::Node, Def::Required),
        Key::new("targetNode", Ty::Node, Def::Required),
    ],
    stream_columns: &["sourceNode", "targetNode", "connected"],
    run: run_has_path,
    ..Entry::BASE
};

/// ALG-011: `gds.dominatorsSimpleFast.stream` and `.write`.
pub(crate) const DOMINATORS: Entry = Entry {
    algs: &[11],
    stream: "gds.dominatorsSimpleFast.stream",
    write: Some("gds.dominatorsSimpleFast.write"),
    keys: &[Key::new("sourceNode", Ty::Node, Def::Required)],
    stream_columns: &["nodeId", "immediateDominator", "dominanceFrontier"],
    write_columns: NODE_WRITE_COLUMNS,
    run: run_dominators,
    write_kind: WriteKind::NodeProp { id: 0, value: 1 },
    ..Entry::BASE
};

/// The dense index of the node of configuration key `key`.
pub(crate) fn key_node<I: Ix>(
    p: &DiskProjection<I>,
    r: &Run<'_, '_>,
    key: &str,
) -> Result<usize, Error> {
    node_index(p, r.cfg.get(key), key)
}

/// The dense indexes of the nodes of a [`Ty::Nodes`] key.
pub(crate) fn key_nodes<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    key: &str,
) -> Result<Vec<usize>, Error> {
    if let Value::List(l) = r.cfg.get(key) {
        // The identifiers and the indexes, two lists that double as they
        // grow, the old buffer held during the move.
        r.mem.grow(l.len() * 6 * size_of::<usize>())?;
    }
    r.cfg
        .nodes(key)
        .into_iter()
        .map(|id| node_index(p, &Value::Node(id), key))
        .collect()
}

/// A reservation for buffers that are freed and allocated again, such as
/// those of one output row: the largest size asked for so far (rmp #416).
#[derive(Debug, Default)]
pub(crate) struct HighWater(usize);

impl HighWater {
    /// Reserves what `bytes` takes beyond the largest size so far.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    pub(crate) fn fit(&mut self, mem: &mut Mem<'_>, bytes: usize) -> Result<(), Error> {
        if bytes > self.0 {
            mem.grow(bytes - self.0)?;
            self.0 = bytes;
        }
        Ok(())
    }
}

/// The bytes a row of one list of `len` nodes takes at most, the list it is
/// made from aside. Per node: the values, 24 bytes as a vector and 24 in
/// the value's `Arc`; their encoding, 9 bytes (`types::record::put_value`)
/// in a buffer that doubles as it grows and stays for the next row.
fn list_row_bytes(len: usize) -> usize {
    len.saturating_mul(72).saturating_add(512)
}

/// The bytes a row of one path of `nodes` nodes takes at most, the nodes
/// and edges it is made from aside. Per node, two identifiers: 16 bytes as
/// a vector, 16 in the value's `Arc`, and an encoding of up to 20 in a
/// buffer as in [`list_row_bytes`].
pub(crate) fn path_value_bytes(nodes: usize) -> usize {
    nodes.saturating_mul(80).saturating_add(512)
}

/// Reserves what the parsed copies of a list of label or type names take:
/// per name, its text twice and at most 256 bytes in the lists of names and
/// tokens, their growth included.
///
/// # Errors
///
/// As [`Mem::grow`].
pub(crate) fn reserve_names(mem: &mut Mem<'_>, names: &Value) -> Result<(), Error> {
    if let Value::List(l) = names {
        let text = |v: &Value| match v {
            Value::String(s) => s.len(),
            _ => 0,
        };
        mem.grow(l.iter().map(|v| 256 + 2 * text(v)).sum())?;
    }
    Ok(())
}

/// `maxDepth` as a limit: `None` for -1.
fn max_depth(r: &Run<'_, '_>) -> Option<u64> {
    u64::try_from(r.cfg.int("maxDepth")).ok()
}

fn run_bfs(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => traverse(p, r, true))
}

fn run_dfs(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => traverse(p, r, false))
}

fn traverse<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    breadth: bool,
) -> Result<Output, Error> {
    let source = key_node(p, r, "sourceNode")?;
    let targets = key_nodes(p, r, "targetNodes")?;
    let depth = max_depth(r);
    let order = if breadth {
        kernels::bfs(p, r.sched, r.mem, source, depth, &targets)?
    } else {
        kernels::dfs(p, r.mem, source, depth, &targets)?
    };
    r.mem.grow(list_row_bytes(order.len()))?;
    let row = vec![
        id_value(p, source),
        Value::List(
            order
                .iter()
                .map(|v| id_value(p, *v))
                .collect::<Vec<_>>()
                .into(),
        ),
        Value::Null,
    ];
    let mut rows = OutRows::new();
    r.emit(&mut rows, row)?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// A positional argument, or 22G03 when it is not of the kind wanted.
fn arg_list(v: &Value, what: &str) -> Result<Vec<String>, Error> {
    match v {
        Value::List(l) => l
            .iter()
            .map(|x| match x {
                Value::String(s) => Ok(s.to_string()),
                _ => Err(type_error(what, "a list of strings")),
            })
            .collect(),
        Value::Null => Ok(Vec::new()),
        _ => Err(type_error(what, "a list of strings")),
    }
}

fn type_error(what: &str, kind: &str) -> Error {
    Error::new(
        codes::C22G03,
        format!("invalid value type: {what} must be {kind}"),
    )
}

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

/// The edge type filter of MAGE's `neighbors` (`DetermineDirection`):
/// the types followed on incoming and on outgoing edges; `None` in a set
/// stands for every type, `Some(None)` for a type no edge has.
#[derive(Debug, Default)]
struct HopTypes {
    incoming: Vec<Option<Option<u64>>>,
    outgoing: Vec<Option<Option<u64>>>,
}

impl HopTypes {
    fn parse(r: &Run<'_, '_>, names: &[String]) -> Result<HopTypes, Error> {
        let mut t = HopTypes::default();
        let names: Vec<String> = if names.is_empty() {
            vec![String::new()]
        } else {
            names.to_vec()
        };
        let tok = |name: &str| -> Option<Option<u64>> {
            if name.is_empty() {
                None
            } else {
                Some(r.token(TokenKind::EdgeType, name))
            }
        };
        for n in &names {
            if n.starts_with('<') && n.ends_with('>') && n.len() >= 2 {
                return Err(invalid("invalid relationship specification"));
            }
            if let Some(rest) = n.strip_prefix('<') {
                t.incoming.push(tok(rest));
            } else if let Some(rest) = n.strip_suffix('>') {
                t.outgoing.push(tok(rest));
            } else {
                t.incoming.push(tok(n));
                t.outgoing.push(tok(n));
            }
        }
        Ok(t)
    }

    fn admits(set: &[Option<Option<u64>>], ty: u64) -> bool {
        set.iter().any(|t| match t {
            None => true,
            Some(t) => *t == Some(ty),
        })
    }
}

/// The levels of new nodes around the start node (MAGE `AtHop`, `ByHop`):
/// level 0 is the start node; the loop stops after `distance` levels, or
/// at the first empty level when `stop_empty`.
fn hop_levels<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    stop_empty: bool,
) -> Result<Option<Vec<Vec<usize>>>, Error> {
    let start = node_index(p, &r.args[0], "node")?;
    reserve_names(r.mem, &r.args[1])?;
    let names = arg_list(&r.args[1], "rel_type")?;
    let distance = match &r.args[2] {
        Value::Int(d) => *d,
        _ => return Err(type_error("distance", "an integer")),
    };
    let types = HopTypes::parse(r, &names)?;
    let n = p.node_count();
    let mut known = r.mem.vec(n, false)?;
    known[start] = true;
    let mut levels = vec![vec![start]];
    // The level in the making, one buffer for all: each node once, since a
    // node is known as soon as it is met.
    let mut set = Vec::new();
    while (levels.len() as i64) <= distance {
        r.mem.check_now()?;
        set.clear();
        for &v in levels.last().expect("a level") {
            if !types.incoming.is_empty() {
                for (u, slot) in p.inc(v) {
                    if !known[u.index()] && HopTypes::admits(&types.incoming, p.edge_type(slot)) {
                        known[u.index()] = true;
                        r.mem.push(&mut set, u.index())?;
                    }
                }
            }
            if !types.outgoing.is_empty() {
                for (w, slot) in p.out(v) {
                    if !known[w.index()] && HopTypes::admits(&types.outgoing, p.edge_type(slot)) {
                        known[w.index()] = true;
                        r.mem.push(&mut set, w.index())?;
                    }
                }
            }
        }
        set.sort_unstable();
        trace!("level", "{} {set:?}", levels.len());
        if set.is_empty() && stop_empty {
            return Ok(None);
        }
        // The level itself too: past the last node every level is empty, and
        // their number is the caller's `distance` (rmp #416).
        r.mem.grow(set.len() * size_of::<usize>())?;
        r.mem.push(&mut levels, set.as_slice().to_vec())?;
    }
    Ok(Some(levels))
}

fn run_at_hop(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => at_hop(p, r))
}

fn at_hop<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let mut rows = OutRows::new();
    if let Some(levels) = hop_levels(p, r, true)? {
        for v in levels.last().expect("a level") {
            r.emit(&mut rows, vec![Value::Node(p.id(*v))])?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_by_hop(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => by_hop(p, r))
}

fn by_hop<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let mut rows = OutRows::new();
    let levels = hop_levels(p, r, false)?.unwrap_or_default();
    let mut held = HighWater::default();
    for level in levels.iter().skip(1) {
        held.fit(r.mem, list_row_bytes(level.len()))?;
        let list: Vec<Value> = level.iter().map(|v| Value::Node(p.id(*v))).collect();
        r.emit(&mut rows, vec![Value::List(list.into())])?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// A relationship direction of MAGE's `path` filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    None,
    Any,
    Incoming,
    Outgoing,
    Both,
}

/// The label filter flags of one node (MAGE `LabelBools`).
#[derive(Debug, Clone, Copy, Default)]
struct LabelBools {
    blacklisted: bool,
    terminated: bool,
    end_node: bool,
    whitelisted: bool,
}

/// MAGE's `PathHelper`: parsed label and relationship filters and hop
/// limits.
#[derive(Debug, Default)]
struct PathHelper {
    termination: Vec<Option<u64>>,
    blacklist: Vec<Option<u64>>,
    whitelist: Vec<Option<u64>>,
    end_list: Vec<Option<u64>>,
    /// Edge type token (or a name no edge has) and its direction.
    rels: Vec<(Option<u64>, Dir)>,
    any_incoming: bool,
    any_outgoing: bool,
    min_hops: i64,
    max_hops: i64,
    filter_start_node: bool,
    begin_sequence_at_start: bool,
}

impl PathHelper {
    fn new(r: &Run<'_, '_>, labels: &[String], rels: &[String]) -> Result<PathHelper, Error> {
        let mut h = PathHelper {
            min_hops: 0,
            max_hops: i64::MAX,
            filter_start_node: true,
            begin_sequence_at_start: true,
            ..PathHelper::default()
        };
        for l in labels {
            let (set, name) = match l.chars().next() {
                Some('-') => (&mut h.blacklist, &l[1..]),
                Some('>') => (&mut h.end_list, &l[1..]),
                Some('+') => (&mut h.whitelist, &l[1..]),
                Some('/') => (&mut h.termination, &l[1..]),
                Some(_) => (&mut h.whitelist, &l[..]),
                None => return Err(invalid("an empty label filter")),
            };
            set.push(r.token(TokenKind::Label, name));
        }
        if rels.is_empty() {
            h.any_incoming = true;
            h.any_outgoing = true;
        }
        for t in rels {
            let starts = t.starts_with('<');
            let ends = t.ends_with('>');
            if t.len() == 1 {
                if starts {
                    h.any_incoming = true;
                } else if ends {
                    h.any_outgoing = true;
                } else {
                    h.rels.push((r.token(TokenKind::EdgeType, t), Dir::Any));
                }
                continue;
            }
            let (name, dir) = match (starts, ends) {
                (true, true) => (&t[1..t.len() - 1], Dir::Both),
                (true, false) => (&t[1..], Dir::Incoming),
                (false, true) => (&t[..t.len() - 1], Dir::Outgoing),
                (false, false) => (&t[..], Dir::Any),
            };
            if name.is_empty() {
                return Err(invalid("an empty relationship filter"));
            }
            h.rels.push((r.token(TokenKind::EdgeType, name), dir));
        }
        Ok(h)
    }

    fn direction(&self, ty: u64) -> Dir {
        // MAGE keeps one direction per type name: the last one given.
        self.rels
            .iter()
            .rev()
            .find(|(t, _)| *t == Some(ty))
            .map_or(Dir::None, |(_, d)| *d)
    }

    fn label_bools<I: Ix>(&self, p: &DiskProjection<I>, v: usize) -> LabelBools {
        let mut b = LabelBools::default();
        let has = |set: &[Option<u64>], l: u64| set.contains(&Some(l));
        for l in p.labels_of(v) {
            b.blacklisted |= has(&self.blacklist, l);
            b.terminated |= has(&self.termination, l);
            b.end_node |= has(&self.end_list, l);
            b.whitelisted |= has(&self.whitelist, l);
        }
        b
    }

    fn whitelisted(&self, w: bool) -> bool {
        self.whitelist.is_empty() || w
    }

    fn labels_valid(&self, b: LabelBools) -> bool {
        let end_activated = !self.end_list.is_empty();
        let termination_activated = !self.termination.is_empty();
        !b.blacklisted
            && ((b.end_node && end_activated)
                || b.terminated
                || (!termination_activated && !end_activated && self.whitelisted(b.whitelisted)))
    }

    fn continue_expanding(&self, b: LabelBools, path_size: i64) -> bool {
        path_size <= self.max_hops
            && ((!b.blacklisted
                && !b.terminated
                && (b.end_node || self.whitelisted(b.whitelisted)))
                || (path_size == 1 && !self.filter_start_node))
    }

    fn any_directed(&self, outgoing: bool) -> bool {
        if outgoing {
            self.any_outgoing
        } else {
            self.any_incoming
        }
    }
}

/// MAGE `PathExpand`: every trail from the start nodes (module
/// documentation). Its lists grow with the length of the trail, which
/// `maxHops` bounds, and with the degrees of its nodes, so each growth is
/// reserved first (rmp #416).
struct Expand<'a, I> {
    p: &'a DiskProjection<I>,
    h: PathHelper,
    nodes: Vec<usize>,
    slots: Vec<usize>,
    /// The edges the nodes of the trail follow, node after node.
    edges: Vec<(usize, usize)>,
    /// The type and other node of the pending `Both` edges of one node.
    seen: Vec<(u64, usize)>,
    out: OutRows,
    row: HighWater,
}

impl<I: Ix> Expand<'_, I> {
    /// The current trail as node, edge, node… (the test trace).
    #[cfg(test)]
    fn trail(&self) -> Vec<u64> {
        let mut t = vec![self.nodes[0] as u64];
        for (slot, v) in self.slots.iter().zip(&self.nodes[1..]) {
            t.push(self.p.edge_id(*slot));
            t.push(*v as u64);
        }
        t
    }

    /// Appends to `edges` the edges MAGE's `ExpandFromRelationships` follows
    /// from the path's last node, incoming first, then outgoing.
    fn candidates(&mut self, mem: &mut Mem<'_>, v: usize) -> Result<(), Error> {
        self.seen.clear();
        for outgoing in [false, true] {
            let adj = if outgoing {
                self.p.out(v)
            } else {
                self.p.inc(v)
            };
            for (w, slot) in adj {
                let w = w.index();
                let ty = self.p.edge_type(slot);
                let wanted = self.h.direction(ty);
                if (wanted == Dir::None && !self.h.any_directed(outgoing))
                    || self.slots.contains(&slot)
                {
                    continue;
                }
                let current = if outgoing {
                    Dir::Outgoing
                } else {
                    Dir::Incoming
                };
                if wanted == Dir::Any || current == wanted || self.h.any_directed(outgoing) {
                    mem.push(&mut self.edges, (w, slot))?;
                } else if wanted == Dir::Both {
                    if outgoing && self.seen.contains(&(ty, w)) {
                        mem.push(&mut self.edges, (w, slot))?;
                    } else {
                        // MAGE records the edge's source: the other node
                        // of an incoming edge, this node of an outgoing
                        // one.
                        mem.push(&mut self.seen, (ty, if outgoing { v } else { w }))?;
                    }
                }
            }
        }
        Ok(())
    }

    /// MAGE's recursive `DFS` from the current path, with an explicit
    /// stack: each frame holds where the edges its node follows start in
    /// `edges` and the next one to take; they end where the next frame's
    /// start. The edges of a frame do not depend on the deeper frames,
    /// which give back every edge they take.
    fn dfs(&mut self, r: &mut Run<'_, '_>) -> Result<(), Error> {
        let mut frames: Vec<(usize, usize)> = Vec::new();
        loop {
            // Enter the path's last node.
            let v = *self.nodes.last().expect("a node");
            let size = self.slots.len() as i64;
            let b = self.h.label_bools(self.p, v);
            trace!("enter", "{:?}", self.trail());
            if size >= self.h.min_hops && size <= self.h.max_hops && self.h.labels_valid(b) {
                trace!("emit", "{:?}", self.trail());
                self.row.fit(r.mem, path_value_bytes(self.nodes.len()))?;
                let path = kernels::path_value(self.p, &self.nodes, &self.slots);
                r.emit(&mut self.out, vec![path])?;
            }
            let start = self.edges.len();
            if self.h.continue_expanding(b, size + 1) {
                r.mem.check_now()?;
                self.candidates(r.mem, v)?;
            }
            r.mem.push(&mut frames, (start, start))?;
            // Take the next edge of the deepest frame that has one.
            loop {
                let Some((start, at)) = frames.last_mut() else {
                    return Ok(());
                };
                if let Some(&(w, slot)) = self.edges.get(*at) {
                    *at += 1;
                    r.mem.push(&mut self.nodes, w)?;
                    r.mem.push(&mut self.slots, slot)?;
                    break;
                }
                self.edges.truncate(*start);
                frames.pop();
                if self.slots.pop().is_some() {
                    self.nodes.pop();
                }
            }
        }
    }
}

fn run_expand(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => expand(p, r))
}

fn expand<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let mut starts = key_nodes(p, r, "start")?;
    starts.sort_unstable();
    starts.dedup();
    reserve_names(r.mem, r.cfg.get("labels"))?;
    reserve_names(r.mem, r.cfg.get("relationships"))?;
    let labels: Vec<String> = r
        .cfg
        .names("labels")
        .into_iter()
        .map(str::to_string)
        .collect();
    let rels: Vec<String> = r
        .cfg
        .names("relationships")
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut h = PathHelper::new(r, &labels, &rels)?;
    h.min_hops = r.cfg.int("minHops");
    h.max_hops = r.cfg.int("maxHops");
    // The edges of the current trail are the trail's own `slots` (at most
    // `maxHops`), not a flag per edge (design Q5 §5.6); the paths are
    // spooled as they are found.
    let mut e = Expand {
        p,
        h,
        nodes: Vec::new(),
        slots: Vec::new(),
        edges: Vec::new(),
        seen: Vec::new(),
        out: OutRows::new(),
        row: HighWater::default(),
    };
    for s in starts {
        e.nodes.clear();
        e.slots.clear();
        r.mem.push(&mut e.nodes, s)?;
        e.dfs(r)?;
    }
    Ok(Output::Rows {
        rows: e.out,
        extra: Vec::new(),
    })
}

/// MAGE `PathSubgraph::BFS`: the returned nodes, in MAGE's order.
fn subgraph<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Vec<usize>, Error> {
    let mut starts = key_nodes(p, r, "startNode")?;
    starts.sort_unstable();
    starts.dedup();
    reserve_names(r.mem, r.cfg.get("labelFilter"))?;
    reserve_names(r.mem, r.cfg.get("relationshipFilter"))?;
    let labels: Vec<String> = r
        .cfg
        .names("labelFilter")
        .into_iter()
        .map(str::to_string)
        .collect();
    let rels: Vec<String> = r
        .cfg
        .names("relationshipFilter")
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut h = PathHelper::new(r, &labels, &rels)?;
    if let Value::Int(max) = r.cfg.get("maxHops")
        && *max >= 0
    {
        h.max_hops = *max;
    }
    if let Value::Int(min) = r.cfg.get("minHops")
        && *min >= 0
    {
        h.min_hops = *min;
    }
    h.filter_start_node = r.cfg.bool("filterStartNode");
    h.begin_sequence_at_start = r.cfg.bool("beginSequenceAtStart");
    let n = p.node_count();
    let mut visited = r.mem.vec(n, false)?;
    // Each node enters the queue once and the result at most twice (once
    // when popped, once as the far end of a `Both` pair); a node's
    // pending `Both` edges are at most its edges (rmp #173). All three are
    // allocated at those capacities, reserved first.
    let widest = (0..n)
        .map(|v| p.out(v).size_hint().0 + p.inc(v).size_hint().0)
        .max()
        .unwrap_or(0);
    r.mem.grow(
        n * size_of::<(usize, i64)>()
            + 2 * n * size_of::<usize>()
            + widest * size_of::<(u64, usize)>(),
    )?;
    let mut queue = std::collections::VecDeque::with_capacity(n);
    for s in &starts {
        queue.push_back((*s, 0i64));
        visited[*s] = true;
    }
    let mut out = Vec::with_capacity(2 * n);
    let mut seen: Vec<(u64, usize)> = Vec::with_capacity(widest);
    while let Some((v, hops)) = queue.pop_front() {
        trace!("pop", "{v} {hops}");
        if hops > h.max_hops {
            continue;
        }
        let b = h.label_bools(p, v);
        if h.filter_start_node || hops != 0 {
            if h.labels_valid(b) {
                out.push(v);
            }
        } else {
            out.push(v);
        }
        if !h.continue_expanding(b, hops + 1) {
            continue;
        }
        seen.clear();
        for outgoing in [false, true] {
            let adj = if outgoing { p.out(v) } else { p.inc(v) };
            for (w, slot) in adj {
                let w = w.index();
                if visited[w] {
                    continue;
                }
                let ty = p.edge_type(slot);
                let wanted = h.direction(ty);
                if (h.begin_sequence_at_start || hops != 0)
                    && wanted == Dir::None
                    && !h.any_directed(outgoing)
                {
                    continue;
                }
                let current = if outgoing {
                    Dir::Outgoing
                } else {
                    Dir::Incoming
                };
                if wanted == Dir::Any || current == wanted || h.any_directed(outgoing) {
                    trace!("push", "{w} {}", hops + 1);
                    visited[w] = true;
                    queue.push_back((w, hops + 1));
                } else if wanted == Dir::Both {
                    if outgoing && seen.contains(&(ty, w)) {
                        trace!("push", "{w} {} both", hops + 1);
                        visited[w] = true;
                        queue.push_back((w, hops + 1));
                        out.push(w);
                    } else {
                        seen.push((ty, if outgoing { v } else { w }));
                    }
                }
            }
        }
    }
    Ok(out)
}

fn run_subgraph_nodes(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => subgraph_nodes(p, r))
}

fn subgraph_nodes<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let nodes = subgraph(p, r)?;
    let mut rows = OutRows::new();
    for v in nodes {
        r.emit(&mut rows, vec![Value::Node(p.id(v))])?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_subgraph_all(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => subgraph_all(p, r))
}

fn subgraph_all<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let nodes = subgraph(p, r)?;
    let mut member = r.mem.vec(p.node_count(), false)?;
    for v in &nodes {
        member[*v] = true;
    }
    // Each relationship once: under `UNDIRECTED` `out` lists an edge from
    // both ends (rmp #71).
    let mut taken = r.mem.vec(p.edge_count(), false)?;
    // The relationships are counted first, so that the list is allocated
    // at its length (rmp #173).
    let mut count = 0usize;
    for v in &nodes {
        for (w, slot) in p.out(*v) {
            if member[w.index()] && !std::mem::replace(&mut taken[slot], true) {
                count += 1;
            }
        }
    }
    taken.fill(false);
    // Each list is a vector and then its copy in the value's `Arc`, after
    // the `Arc`'s two counters; the row's encoding takes at most 9 bytes
    // per node or relationship (`types::record::put_value`) and a few for
    // the headers.
    let lists = nodes.len() + count;
    r.mem
        .grow(2 * lists * size_of::<Value>() + 2 * 2 * size_of::<usize>())?;
    let mut rels = Vec::with_capacity(count);
    for v in &nodes {
        for (w, slot) in p.out(*v) {
            if member[w.index()] && !std::mem::replace(&mut taken[slot], true) {
                rels.push(Value::Edge(p.edge_id(slot)));
            }
        }
    }
    let list: Vec<Value> = nodes.iter().map(|v| Value::Node(p.id(*v))).collect();
    let mut rows = OutRows::new();
    rows.reserve_row(r.mem, 9 * lists + 64)?;
    r.emit(
        &mut rows,
        vec![Value::List(list.into()), Value::List(rels.into())],
    )?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_random_walk(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => random_walk(p, r))
}

/// Runs the status check ([`super::sched::Sched::go_on`]) once per
/// [`Pace::UNITS`] units of work, for a loop inside a block whose length
/// depends on the data or on a setting (rmp #417). A check reads the clock,
/// so one per step would cost more than the step.
pub(super) struct Pace<'a> {
    sched: &'a super::sched::Sched,
    left: usize,
}

impl<'a> Pace<'a> {
    /// The units between two checks: an element compared or an edge read,
    /// a few nanoseconds each when it is in memory.
    const UNITS: usize = 1 << 18;

    pub(super) fn new(sched: &'a super::sched::Sched) -> Pace<'a> {
        Pace {
            sched,
            left: Pace::UNITS,
        }
    }

    /// Counts `units` of work; `false` once the statement is stopped, as
    /// [`super::sched::Sched::go_on`].
    pub(super) fn spend(&mut self, units: usize) -> bool {
        if units < self.left {
            self.left -= units;
            return true;
        }
        self.left = Pace::UNITS;
        self.sched.go_on()
    }
}

/// The parameters of a walk.
struct Walk {
    length: usize,
    per_node: usize,
    back: f64,
    out: f64,
    weighted: bool,
}

/// The bytes a walk holds per node at most (rmp #416). Its nodes and edges
/// are two vectors that double as they grow: 40 bytes during the last move,
/// 32 after it. Then its values: the list of nodes, 24 bytes as a vector and
/// 24 in its `Arc`; the path, two identifiers, 16 and 16. Last, the row's
/// encoding: 9 bytes in the list and up to 20 in the path, in a buffer that
/// doubles too and stays for the next walk of the block. So 58 + 96 bytes
/// while the values are built, and 32 + 40 + 87 while they are encoded.
const WALK_NODE: usize = 160;

fn random_walk<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let mut starts = key_nodes(p, r, "sourceNodes")?;
    starts.sort_unstable();
    starts.dedup();
    let all = starts.is_empty();
    let w = Walk {
        length: usize::try_from(r.cfg.int("walkLength")).unwrap_or(usize::MAX),
        per_node: usize::try_from(r.cfg.int("walksPerNode")).unwrap_or(usize::MAX),
        back: 1.0 / r.cfg.float("returnFactor"),
        out: 1.0 / r.cfg.float("inOutFactor"),
        weighted: r.cfg.str("relationshipWeightProperty").is_some(),
    };
    if w.weighted && p.edge_values(0).any(|x| x.is_nan() || x < 0.0) {
        return Err(invalid(
            "the relationship weights of a random walk must be numbers of at least 0",
        ));
    }
    // The walks are spooled block by block (design Q5 §5.6, 006): per
    // worker, one walk and its row ([`WALK_NODE`]), and the choices of one step,
    // as many as the largest degree (rmp #159).
    let widest = (0..p.node_count())
        .map(|v| p.out_degree(v))
        .max()
        .unwrap_or(0);
    // With factors other than 1, the sorted targets of the previous node
    // of a step too ([`one_walk`]).
    let biased = w.back != 1.0 || w.out != 1.0;
    let per_choice = size_of::<(usize, usize, f64)>() + if biased { size_of::<usize>() } else { 0 };
    r.sched.reduce_workers(
        r.mem,
        0,
        w.length
            .saturating_add(1)
            .saturating_mul(WALK_NODE)
            .saturating_add(1024)
            .saturating_add(widest.saturating_mul(per_choice)),
    )?;
    let seed = r.cfg.seed();
    let starts = &starts;
    let w = &w;
    let mut rows = OutRows::new();
    let sched = r.sched;
    sched.map_spooled(r.mem, &mut rows, |b, range, out| {
        let mut rng = super::sched::rng(seed, b);
        // PERF: one buffer of choices and of the previous node's targets
        // per block, not per walk (rmp #240: 15.4 GB allocated for 80 000
        // walks on a wiki-Talk prefix).
        let mut bufs = (
            Vec::with_capacity(widest),
            Vec::with_capacity(if biased { widest } else { 0 }),
        );
        let lo = starts.partition_point(|v| *v < range.start);
        let hi = starts.partition_point(|v| *v < range.end);
        let mut pace = Pace::new(sched);
        let nodes: Box<dyn Iterator<Item = usize>> = if all {
            Box::new(range)
        } else {
            Box::new(starts[lo..hi].iter().copied())
        };
        for s in nodes {
            // GDS starts no walk from a node without outgoing edges
            // (`traversal/RandomWalkTask.java` `run`; rmp #71).
            if p.out(s).next().is_none() {
                continue;
            }
            for _ in 0..w.per_node {
                // The number of walks is the caller's, not the block's.
                if !sched.go_on() {
                    return Ok(());
                }
                let Some((nodes, slots)) = one_walk(p, w, s, &mut bufs, &mut rng, &mut pace) else {
                    return Ok(());
                };
                let ids: Vec<Value> = nodes.iter().map(|v| id_value(p, *v)).collect();
                let path = kernels::path_value(p, &nodes, &slots);
                out.emit(&[Value::List(ids.into()), path])?;
            }
        }
        p.check()
    })?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// One walk from `s`: its nodes and the edges taken. `bufs` holds the
/// choices of a step and the sorted targets of the previous node, with a
/// capacity of the largest out-degree. `None` once the statement is
/// stopped: the length of a walk is the caller's (rmp #417).
///
/// With `returnFactor` and `inOutFactor` both 1 every factor is 1.0 and
/// `x * 1.0 == x`, so the test of the previous node's edges is skipped;
/// otherwise it is a binary search in that node's sorted targets, read
/// once per step instead of once per candidate (rmp #240: 93.6 % of 006's
/// time was the per-candidate scan).
fn one_walk<I: Ix>(
    p: &DiskProjection<I>,
    w: &Walk,
    s: usize,
    bufs: &mut (Vec<(usize, usize, f64)>, Vec<usize>),
    rng: &mut rand::rngs::ChaCha8Rng,
    pace: &mut Pace<'_>,
) -> Option<(Vec<usize>, Vec<usize>)> {
    let biased = w.back != 1.0 || w.out != 1.0;
    let (choices, near) = bufs;
    let mut nodes = vec![s];
    let mut slots = Vec::new();
    while nodes.len() < w.length {
        let v = *nodes.last().expect("a node");
        let prev = (nodes.len() >= 2).then(|| nodes[nodes.len() - 2]);
        choices.clear();
        if biased && let Some(prev) = prev {
            near.clear();
            near.extend(p.out(prev).map(|(u, _)| u.index()));
            near.sort_unstable();
        }
        let mut total = 0.0;
        for (t, slot, mut x) in p.out_w(v, w.weighted) {
            let t = t.index();
            if biased && let Some(prev) = prev {
                x *= if t == prev {
                    w.back
                } else if near.binary_search(&t).is_ok() {
                    1.0
                } else {
                    w.out
                };
            }
            total += x;
            choices.push((t, slot, total));
        }
        if !pace.spend(1 + choices.len() + near.len()) {
            return None;
        }
        if choices.is_empty() || total <= 0.0 {
            trace!("stop", "{v}");
            break;
        }
        let u: f64 = rng.random::<f64>() * total;
        let at = choices
            .partition_point(|(_, _, c)| *c <= u)
            .min(choices.len() - 1);
        trace!(
            "step",
            "{prev:?} {v} {:?} {u:?} -> {}",
            choices.iter().map(|c| (c.0, c.2)).collect::<Vec<_>>(),
            choices[at].0
        );
        nodes.push(choices[at].0);
        slots.push(choices[at].1);
    }
    Some((nodes, slots))
}

fn run_topological_sort(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => topological_sort(p, r))
}

fn topological_sort<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let levels = kernels::levels(p, r.sched, r.mem)?;
    let with_distance = r.cfg.bool("computeMaxDistanceFromSource");
    let mut rows = OutRows::new();
    for (k, level) in levels.iter().enumerate() {
        for v in level {
            let d = if with_distance {
                Value::Float(k as f64)
            } else {
                Value::Null
            };
            r.emit(&mut rows, vec![id_value(p, *v), d])?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_ancestors(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => reach(p, r, false))
}

fn run_descendants(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => reach(p, r, true))
}

/// The nodes reachable from `start` over outgoing (`forward`) or incoming
/// edges, `start` first, in breadth-first order; the search ends once it
/// meets `until`. The list is the search's queue too, and each growth of it
/// is reserved first.
fn reached<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    start: usize,
    forward: bool,
    until: Option<usize>,
) -> Result<Vec<usize>, Error> {
    let mut seen = r.mem.vec(p.node_count(), false)?;
    let mut order = Vec::new();
    seen[start] = true;
    r.mem.push(&mut order, start)?;
    let mut at = 0;
    while let Some(&v) = order.get(at) {
        at += 1;
        r.mem.st.tick()?;
        let adj = if forward { p.out(v) } else { p.inc(v) };
        for (w, _) in adj {
            let w = w.index();
            if !seen[w] {
                trace!("visit", "{w} from {v}");
                seen[w] = true;
                r.mem.push(&mut order, w)?;
                if until == Some(w) {
                    return Ok(order);
                }
            }
        }
    }
    Ok(order)
}

/// The nodes reachable from the argument node over outgoing
/// (`forward`) or incoming edges, in breadth-first order, without the
/// node itself (module documentation).
fn reach<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    forward: bool,
) -> Result<Output, Error> {
    let start = node_index(p, &r.args[0], "node")?;
    let order = reached(p, r, start, forward, None)?;
    r.mem.grow(list_row_bytes(order.len()))?;
    let list: Vec<Value> = order[1..].iter().map(|v| Value::Node(p.id(*v))).collect();
    let mut rows = OutRows::new();
    r.emit(&mut rows, vec![Value::List(list.into())])?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_has_path(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => has_path(p, r))
}

fn has_path<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let a = key_node(p, r, "sourceNode")?;
    let b = key_node(p, r, "targetNode")?;
    let connected = a == b || reached(p, r, a, true, Some(b))?.last() == Some(&b);
    let mut rows = OutRows::new();
    r.emit(
        &mut rows,
        vec![id_value(p, a), id_value(p, b), Value::Bool(connected)],
    )?;
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

fn run_dominators(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => dominators(p, r))
}

/// The immediate dominator of each node reached from `root`, by position in
/// `order`, a breadth-first order of those nodes whose first is `root`,
/// which gets itself; `at` holds each node's position, [`NONE`] if not
/// reached.
///
/// Cooper, Harvey and Kennedy's iterative algorithm ("A Simple, Fast
/// Dominance Algorithm", 2001) over a breadth-first order, as the variant
/// IBFS of Georgiadis, Tarjan and Werneck ("Finding Dominators in Practice",
/// 2006): every dominator of a node is nearer to the root, so it comes first
/// in that order, which is all that climbing the tree needs. The
/// predecessors are read from the projection, so the memory is O(N); those
/// that petgraph's `simple_fast` collects are O(E) (rmp #416). The dominators
/// of a graph are unique, so both give the same.
///
/// # Errors
///
/// As [`Mem::grow`]; 25N14 once the statement is stopped.
fn immediate_dominators<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    order: &[usize],
    at: &[usize],
) -> Result<Vec<usize>, Error> {
    let mut doms = r.mem.vec(order.len(), NONE)?;
    doms[0] = 0;
    let mut changed = true;
    while changed {
        changed = false;
        for (i, v) in order.iter().enumerate().skip(1) {
            r.mem.st.tick()?;
            // The nearest common ancestor of the predecessors met so far.
            // The node that reached `v` first is one, so it is before `i`.
            let mut best = NONE;
            for (u, _) in p.inc(*v) {
                let mut u = at[u.index()];
                if u == NONE || doms[u] == NONE {
                    continue;
                }
                if best == NONE {
                    best = u;
                }
                while best != u {
                    if best > u {
                        best = doms[best];
                    } else {
                        u = doms[u];
                    }
                }
            }
            if best != doms[i] {
                doms[i] = best;
                changed = true;
            }
        }
    }
    Ok(doms)
}

fn dominators<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let root = key_node(p, r, "sourceNode")?;
    let n = p.node_count();
    let order = reached(p, r, root, true, None)?;
    let mut at = r.mem.vec(n, NONE)?;
    for (i, v) in order.iter().enumerate() {
        at[*v] = i;
    }
    let doms = immediate_dominators(p, r, &order, &at)?;
    // Reached nodes have an immediate dominator; the root has NONE.
    let mut idom = r.mem.vec(n, NONE)?;
    let reached = |v: usize| at[v] != NONE;
    for v in (0..n).filter(|v| *v != root && reached(*v)) {
        idom[v] = order[doms[at[v]]];
        trace!("idom", "{v} {}", idom[v]);
    }
    // The dominance frontiers as `(v, u)` pairs, sorted and deduplicated
    // by one sort keyed `v ‖ u` (design Q5 §5.6): their total can exceed
    // `n`.
    let mut frontier = RunCsr::new(r.mem, n, false, Equal::Dedupe);
    let mut seq = 0u64;
    let mut preds: Vec<usize> = Vec::new();
    for u in (0..n).filter(|u| reached(*u)) {
        r.mem.st.tick()?;
        preds.clear();
        for (x, _) in p.inc(u) {
            r.mem.push(&mut preds, x.index())?;
        }
        preds.sort_unstable();
        preds.dedup();
        if u == root || preds.len() >= 2 {
            for &x in &preds {
                let mut v = x;
                if !reached(v) {
                    continue;
                }
                while v != idom[u] {
                    trace!("frontier", "{v} gets {u}");
                    frontier.push(r.mem, v, u, seq, 0)?;
                    seq += 1;
                    if v == root {
                        break;
                    }
                    v = idom[v];
                }
            }
        }
    }
    p.check()?;
    let frontier = Derived::new(frontier.finish(r.mem)?, p.sticky_arc());
    let mut rows = OutRows::new();
    let mut held = HighWater::default();
    for v in (0..n).filter(|v| reached(*v)) {
        let f = frontier.of(v);
        held.fit(r.mem, list_row_bytes(f.len()))?;
        let dom = if idom[v] == NONE {
            Value::Null
        } else {
            id_value(p, idom[v])
        };
        let mut list: Vec<Value> = Vec::with_capacity(f.len());
        list.extend(f.iter().map(|x| id_value(p, x)));
        r.emit(
            &mut rows,
            vec![id_value(p, v), dom, Value::List(list.into())],
        )?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

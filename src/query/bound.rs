//! The bound form: what the binder ([`super::binder`]) produces and the
//! planner ([`super::plan`]) consumes ([TS-20] Binder; rmp #43).
//!
//! A statement binds to a [`Query`]: one row of slots for the whole
//! statement (its *frame*), the parameter names in order of first use,
//! the graphs it reads or writes, and a pipeline of [`Part`]s, each
//! operating on the binding table the previous one produced, as GQL's
//! linear composition does. Every variable is a slot with a kind, a
//! degree and a static type ([`SlotInfo`]); parameters are
//! [`super::expr::Expr::Param`] indexes and are never inlined.
//!
//! The layout (a bound procedure of bound statements with a data schema,
//! catalog statements resolved against the catalog, graph references
//! resolved per part) follows miniGU @ `fc2ccf5`
//! `minigu/gql/planner/src/bound/*.rs` (Apache-2.0), adapted to slots: a
//! frame of slots per statement, as Memgraph's symbol table and frame
//! (R-MG `src/query/frontend/semantic/symbol_table.hpp`, studied only)
//! and Neo4j's slotted runtime do.
//!
//! [TS-20]: ../../../docs/technical-spec/query-engine.md

use super::aggregate::AggKind;
use super::ast::{EndTransaction, PathMode};
use super::expr::{Expr, Slot};
use crate::storage::graph::{IN, OUT, UND};

/// The kind of a variable (TS-20 Binder).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VarKind {
    Node,
    Edge,
    Value,
}

/// The degree of a variable ([GPML] §4.4, §4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Degree {
    /// Bound to one element in every match.
    Singleton,
    /// Bound in only some matches: declared in one operand of a union or
    /// alternation, or under `?`.
    Conditional,
    /// Bound to a list of elements: declared under a quantifier.
    Group,
}

/// The static type of a variable: an element reference type, or dynamic.
/// Values are typed when they are evaluated (TS-21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ty {
    /// A dynamic type: known only at run time.
    Any,
    /// A node reference (IW011, IW012).
    Node,
    /// An edge reference (IW011).
    Edge,
}

/// One slot of the frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SlotInfo {
    /// The variable's name; generated for anonymous elements and hidden
    /// slots (`$`-prefixed, which no identifier can be).
    pub(crate) name: Box<str>,
    /// Its kind.
    pub(crate) kind: VarKind,
    /// Its degree.
    pub(crate) degree: Degree,
    /// Its static type.
    pub(crate) ty: Ty,
    /// The graph its element lies in: an index into [`Query::graphs`].
    pub(crate) graph: Option<usize>,
}

/// A bound program (`gqlProgram`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Program {
    /// `SESSION SET SCHEMA` and `SESSION SET GRAPH` commands, resolved to
    /// catalog object identifiers.
    pub(crate) session: Vec<SessionCmd>,
    /// `START TRANSACTION` (GT01).
    pub(crate) start: bool,
    /// The procedure body.
    pub(crate) body: Option<Body>,
    /// `COMMIT` or `ROLLBACK` (GT01).
    pub(crate) end: Option<EndTransaction>,
    /// `SESSION CLOSE`.
    pub(crate) close: bool,
}

/// A session command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionCmd {
    /// The session's current schema becomes this schema.
    Schema(u64),
    /// The session's current graph becomes this graph.
    Graph(u64),
}

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Body {
    /// A query or data-modifying statement.
    Query(Query),
    /// Catalog-modifying statements (GC01, GC04), run in order.
    Catalog(Vec<CatalogOp>),
}

/// What a statement does, as Bolt's `type` (`interfaces.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatementKind {
    Read,
    Write,
    ReadWrite,
}

/// A query or data-modifying statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Query {
    /// The frame.
    pub(crate) slots: Vec<SlotInfo>,
    /// The parameter names, in order of first use.
    pub(crate) params: Vec<Box<str>>,
    /// The graphs used, as catalog object identifiers.
    pub(crate) graphs: Vec<u64>,
    /// The pipeline.
    pub(crate) parts: Vec<Part>,
    /// The result columns: name and slot; empty for `FINISH` and for a
    /// statement without a result.
    pub(crate) columns: Vec<(Box<str>, Slot)>,
    /// The `EXISTS` and value query subqueries, by [`Expr::Exists`] and
    /// [`Expr::ValueQuery`] index.
    pub(crate) subqueries: Vec<Vec<Part>>,
    /// Read, write or both.
    pub(crate) kind: StatementKind,
}

/// One stage of the pipeline.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Part {
    /// `MATCH` or `OPTIONAL MATCH` of a graph pattern in a graph.
    Match {
        optional: bool,
        graph: usize,
        pattern: Pattern,
    },
    /// Keeps the rows for which the predicate is TRUE.
    Filter(Expr),
    /// A projection: `RETURN`, `SELECT`, the result of a nested query.
    Project(Project),
    /// `ORDER BY`: keys and whether each is descending.
    Sort(Vec<(Expr, bool)>),
    /// `FOR alias IN source` (GQ10, rmp #172): one row per element of the
    /// list `source`, with the element in `alias`.
    For { alias: Slot, source: Expr },
    /// `OFFSET` and `LIMIT` (GQ12, GQ13): each an INT64 literal or a
    /// parameter, checked when the statement runs.
    Page {
        offset: Option<Expr>,
        limit: Option<Expr>,
    },
    /// `INSERT`.
    Insert {
        graph: usize,
        pattern: InsertPattern,
    },
    /// `SET`.
    Set { graph: usize, items: Vec<SetItem> },
    /// `REMOVE`.
    Remove {
        graph: usize,
        items: Vec<RemoveItem>,
    },
    /// `[DETACH | NODETACH] DELETE` (GD03, GD04): the delete items, each a
    /// value expression, and whether the delete detaches.
    Delete {
        graph: usize,
        detach: bool,
        items: Vec<Expr>,
    },
    /// A named procedure call (GP04; rmp #50): the routine, one argument
    /// per parameter (defaults filled in), the result columns it yields
    /// (column index, slot), and its working graph.
    Call {
        routine: crate::proc::RoutineRef,
        args: Vec<Expr>,
        yields: Vec<(usize, Slot)>,
        graph: usize,
    },
}

/// A projection. Without aggregates, every item is computed per row.
/// With aggregates, the plain items are the grouping keys (implicit
/// grouping, as Neo4j and zu `binder.rs:4558-4600` do), each aggregate
/// is computed per group, and `post` computes the items that combine
/// aggregates from the key and aggregate slots.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Project {
    /// Per-row items, or grouping keys: output slot and expression.
    pub(crate) items: Vec<(Slot, Expr)>,
    /// Aggregates: output slot, function, `DISTINCT`, argument.
    pub(crate) aggregates: Vec<(Slot, AggKind, bool, Expr)>,
    /// Items over the key and aggregate slots, computed per group.
    pub(crate) post: Vec<(Slot, Expr)>,
    /// `DISTINCT`: the output rows are deduplicated over `output`.
    pub(crate) distinct: bool,
    /// `HAVING`.
    pub(crate) having: Option<Expr>,
    /// The slots the projection outputs, in item order.
    pub(crate) output: Vec<Slot>,
}

/// A graph pattern of one `MATCH`, normalised: node and edge variables,
/// and the conjuncts of its label tests, property specifications, element
/// `WHERE` clauses, graph-pattern `WHERE` clause and edge uniqueness.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pattern {
    /// The node variables.
    pub(crate) nodes: Vec<PNode>,
    /// The edges, each pointing right after normalisation, and the
    /// quantified steps ([`PEdge::rep`]).
    pub(crate) edges: Vec<PEdge>,
    /// The predicates, as conjuncts.
    pub(crate) predicates: Vec<Expr>,
    /// The path values the pattern computes once its elements are bound
    /// (rmp #201): the slot, and the slots of its parts in path order (a
    /// node, then an edge and a node, or the walk slot of a quantified
    /// step, which holds its own end node, per step).
    pub(crate) paths: Vec<(Slot, Vec<Slot>)>,
    /// The selective path patterns (rmp #200), each matched after the
    /// rest of the pattern, with its own elements.
    pub(crate) searches: Vec<SearchPattern>,
    /// Conjuncts evaluated after the selective path patterns: the
    /// graph-pattern `WHERE` conjuncts that read an element inside one of
    /// them (other than its end nodes) or its path, and the edge
    /// uniqueness checks of their edges.
    pub(crate) post: Vec<Expr>,
}

/// A quantified step of a pattern (rmp #199; G035, G036): from its edge's
/// `src` node to its `dst` node through `min..=max` iterations of `body`,
/// each a trail of the body from its `entry` node to its `exit` node, the
/// exit of one iteration being the entry of the next. The step's edge
/// slot ([`PEdge::slot`]) holds the walk it matched, as a path value from
/// the `src` node to the `dst` node.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Repeat {
    /// The fewest iterations.
    pub(crate) min: u64,
    /// The most iterations; `None` for an unbounded quantifier.
    pub(crate) max: Option<u64>,
    /// One iteration, with its own slots.
    pub(crate) body: Pattern,
    /// The body's first node.
    pub(crate) entry: Slot,
    /// The body's last node.
    pub(crate) exit: Slot,
    /// The body's elements in path order: `entry`, then an edge and a
    /// node per edge, ending with `exit`.
    pub(crate) walk: Vec<Slot>,
    /// The group variables (G035, G036): the body slot an iteration binds
    /// and the slot of the list of its values over the iterations.
    pub(crate) groups: Vec<(Slot, Slot)>,
    /// A shortest-path search over the step (rmp #200), when the step is
    /// the whole of a selective path pattern whose selector a
    /// breadth-first search answers: `Some(true)` keeps every shortest
    /// path per pair of end nodes, `Some(false)` one.
    pub(crate) shortest: Option<bool>,
}

/// The selector of a selective path pattern (G005, G016–G020): which of
/// the paths that share their end nodes it keeps. `ALL` (G015) keeps every
/// path and binds as a pattern without selector.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Selector {
    /// `ANY [k]`: `k` paths of the partition, any of them.
    Any(Expr),
    /// `ALL`, for a path pattern that the matcher of [`Product`] runs:
    /// every path.
    All,
    /// `ALL SHORTEST`: every path of the shortest length.
    AllShortest,
    /// `ANY SHORTEST`: one path of the shortest length.
    AnyShortest,
    /// `SHORTEST k`: the `k` shortest paths.
    Shortest(Expr),
    /// `SHORTEST k GROUPS`: every path of the `k` shortest lengths.
    ShortestGroups(Expr),
}

/// A selective path pattern (rmp #200): its own elements and the
/// predicates its selection follows (its element predicates, and the
/// graph-pattern `WHERE` conjuncts that read only its end nodes and
/// variables bound before it), the selector, its end nodes and the slot
/// of its path.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SearchPattern {
    /// The path pattern; its [`Pattern::paths`] computes `path`.
    pub(crate) pattern: Pattern,
    /// The selector.
    pub(crate) selector: Selector,
    /// The slots of its first and last nodes.
    pub(crate) ends: (Slot, Slot),
    /// The slot of its path value.
    pub(crate) path: Slot,
    /// Whether no predicate of the pattern reads an element between its end
    /// nodes, a group variable or its path other than the edge the predicate
    /// is of, so that a breadth-first search over nodes can answer it.
    pub(crate) plain: bool,
    /// The path pattern as an expression, when the join plan of `pattern`
    /// cannot match it; `pattern` then holds its end nodes alone.
    pub(crate) product: Option<Box<Product>>,
}

/// A condition of an element or of a parenthesized path pattern, with the
/// slots it reads, those its subqueries read included.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Check {
    /// The condition.
    pub(crate) expr: Expr,
    /// The slots it reads.
    pub(crate) reads: Vec<Slot>,
}

/// A path pattern expression that the path matcher runs
/// ([`crate::query::plan::product`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PathExpr {
    /// A node pattern; without a slot it only says that a node is there.
    Node {
        slot: Option<Slot>,
        checks: Vec<Check>,
    },
    /// An edge pattern; `ty` as in [`PEdge::ty`].
    Edge {
        slot: Option<Slot>,
        dirs: Dirs,
        ty: Option<Option<u64>>,
        checks: Vec<Check>,
    },
    /// Its parts one after another.
    Concat(Vec<PathExpr>),
    /// A path pattern union, or with `multiset` a multiset alternation.
    Union {
        multiset: bool,
        branches: Vec<PathExpr>,
    },
    /// A questioned path primary.
    Optional(Box<PathExpr>),
    /// A quantified path primary: `inner` holds the slots of an iteration,
    /// `groups` those a list outside it collects.
    Quant {
        min: u64,
        max: Option<u64>,
        body: Box<PathExpr>,
        inner: Vec<Slot>,
        groups: Vec<(Slot, Slot)>,
    },
    /// A parenthesized path pattern with a path mode, a subpath variable or
    /// a `WHERE` clause.
    Group {
        mode: Option<PathMode>,
        path: Option<Slot>,
        body: Box<PathExpr>,
        checks: Vec<Check>,
    },
}

impl PathExpr {
    /// Calls `f` on the expression and on each one inside it, parents first.
    pub(crate) fn walk<'a>(&'a self, f: &mut impl FnMut(&'a PathExpr)) {
        f(self);
        match self {
            PathExpr::Node { .. } | PathExpr::Edge { .. } => {}
            PathExpr::Concat(xs) | PathExpr::Union { branches: xs, .. } => {
                xs.iter().for_each(|x| x.walk(f));
            }
            PathExpr::Optional(x)
            | PathExpr::Quant { body: x, .. }
            | PathExpr::Group { body: x, .. } => x.walk(f),
        }
    }

    /// Its own conditions.
    pub(crate) fn checks(&self) -> &[Check] {
        match self {
            PathExpr::Node { checks, .. }
            | PathExpr::Edge { checks, .. }
            | PathExpr::Group { checks, .. } => checks,
            _ => &[],
        }
    }

    /// Every slot it binds, each once.
    pub(crate) fn slots(&self) -> Vec<Slot> {
        let mut out = std::collections::BTreeSet::new();
        self.walk(&mut |e| match e {
            PathExpr::Node { slot, .. } | PathExpr::Edge { slot, .. } => out.extend(*slot),
            PathExpr::Group { path, .. } => out.extend(*path),
            PathExpr::Quant { groups, .. } => out.extend(groups.iter().map(|(_, g)| *g)),
            _ => {}
        });
        out.into_iter().collect()
    }
}

impl Product {
    /// Whether the pattern declares `slot`, which no earlier part bound.
    pub(crate) fn declares(&self, slot: Slot) -> bool {
        self.fresh.contains(&slot)
    }
}

/// A path pattern run by the path matcher.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Product {
    /// The path pattern expression.
    pub(crate) expr: PathExpr,
    /// The path modes the whole path follows: that of its prefix, and TRAIL
    /// under DIFFERENT EDGES; none for a walk.
    pub(crate) modes: Vec<PathMode>,
    /// The slots of its variables: two matches whose path, variables and
    /// alternation operands are equal are one match.
    pub(crate) named: Vec<Slot>,
    /// Every slot the pattern binds that no earlier part bound.
    pub(crate) fresh: Vec<Slot>,
}

/// A node variable of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PNode {
    /// Its slot.
    pub(crate) slot: Slot,
    /// Whether an earlier part bound it (an implicit join).
    pub(crate) bound: bool,
}

/// The directions in which an edge pattern matches an edge, seen from the
/// node it leaves: a set of right (the node is the edge's source), left
/// (its target) and undirected (G043, GH02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dirs(u8);

impl Dirs {
    /// No direction.
    pub(crate) const NONE: Dirs = Dirs(0);
    /// `-[]->`.
    pub(crate) const RIGHT: Dirs = Dirs(1 << OUT);
    /// `<-[]-`.
    pub(crate) const LEFT: Dirs = Dirs(1 << IN);
    /// `~[]~`.
    pub(crate) const UNDIRECTED: Dirs = Dirs(1 << UND);
    /// `<-[]->`.
    pub(crate) const LEFT_OR_RIGHT: Dirs = Dirs(1 << OUT | 1 << IN);
    /// `<~[]~`.
    pub(crate) const LEFT_OR_UNDIRECTED: Dirs = Dirs(1 << IN | 1 << UND);
    /// `~[]~>`.
    pub(crate) const UNDIRECTED_OR_RIGHT: Dirs = Dirs(1 << UND | 1 << OUT);
    /// `-[]-`.
    pub(crate) const ANY: Dirs = Dirs(1 << OUT | 1 << IN | 1 << UND);

    /// Whether the set holds the adjacency direction `dir`
    /// ([`crate::storage::graph`]).
    pub(crate) fn has(self, dir: u8) -> bool {
        self.0 & (1 << dir) != 0
    }

    /// The same edges seen from the node at their other end.
    pub(crate) fn flipped(self) -> Dirs {
        let mut out = Dirs(self.0 & (1 << UND));
        if self.has(OUT) {
            out.0 |= 1 << IN;
        }
        if self.has(IN) {
            out.0 |= 1 << OUT;
        }
        out
    }

    /// Takes the first adjacency direction out of the set.
    pub(crate) fn take(&mut self) -> Option<u8> {
        let d = [OUT, IN, UND].into_iter().find(|d| self.has(*d))?;
        self.0 &= !(1 << d);
        Some(d)
    }

    /// The directed ones of the set, 0 to 2.
    pub(crate) fn directed(self) -> u32 {
        (self.0 & Dirs::LEFT_OR_RIGHT.0).count_ones()
    }

    /// Whether a walk may cross one edge both ways: the set holds the
    /// undirected direction, or right and left.
    pub(crate) fn both_ways(self) -> bool {
        self.has(UND) || self.directed() == 2
    }

    /// Whether the entry `a`, read for a pattern of these directions, was
    /// already met: a directed self-loop has an outgoing and an incoming
    /// entry.
    pub(crate) fn met(self, a: &crate::storage::graph::Adj) -> bool {
        a.dir == IN && a.nbr == a.node && self.has(OUT)
    }
}

/// An edge of a pattern, from `src` to `dst` (indexes into
/// [`Pattern::nodes`]), or a quantified step between them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PEdge {
    /// Its slot.
    pub(crate) slot: Slot,
    /// Its source node.
    pub(crate) src: usize,
    /// Its target node.
    pub(crate) dst: usize,
    /// Its edge type when its label expression is one edge type: `Some`
    /// of the token, `Some(None)` for a type no edge has.
    pub(crate) ty: Option<Option<u64>>,
    /// Whether an earlier part bound it.
    pub(crate) bound: bool,
    /// The directions in which it matches an edge, seen from `src` (G043,
    /// GH02).
    pub(crate) dirs: Dirs,
    /// The quantified step it stands for (rmp #199); `None` for an edge.
    pub(crate) rep: Option<Box<Repeat>>,
}

/// A label, edge type or property key by name, with its token if one
/// exists (an insert creates a missing one when it runs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Name {
    /// The name.
    pub(crate) name: Box<str>,
    /// The token, if the token table holds the name.
    pub(crate) token: Option<u64>,
}

/// A property key.
pub(crate) type PropKey = Name;

/// An insert graph pattern.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InsertPattern {
    /// Its nodes: new ones, and bound variables it refers to.
    pub(crate) nodes: Vec<INode>,
    /// Its edges, oriented from source to target.
    pub(crate) edges: Vec<IEdge>,
}

/// A node of an insert pattern.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct INode {
    /// Its slot.
    pub(crate) slot: Slot,
    /// Whether it refers to a node an earlier part bound.
    pub(crate) existing: bool,
    /// Its labels.
    pub(crate) labels: Vec<Name>,
    /// Its properties.
    pub(crate) props: Vec<(PropKey, Expr)>,
}

/// An edge of an insert pattern.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IEdge {
    /// Its slot.
    pub(crate) slot: Slot,
    /// Its source node (an index into [`InsertPattern::nodes`]).
    pub(crate) src: usize,
    /// Its target node.
    pub(crate) dst: usize,
    /// Its edge type.
    pub(crate) ty: Name,
    /// Its properties.
    pub(crate) props: Vec<(PropKey, Expr)>,
}

/// A `SET` item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SetItem {
    /// `SET x.p = v`.
    Prop(Slot, PropKey, Expr),
    /// `SET x = {p: v, …}`: replaces every property.
    All(Slot, Vec<(PropKey, Expr)>),
    /// `SET x:L` or `SET x IS L` (GD02): adds a label to a node.
    Label(Slot, Name),
}

impl SetItem {
    /// The values the item assigns, in the order they are written.
    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        let (one, all) = match self {
            SetItem::Prop(_, _, e) => (Some(e), None),
            SetItem::All(_, props) => (None, Some(props)),
            SetItem::Label(..) => (None, None),
        };
        one.into_iter()
            .chain(all.into_iter().flatten().map(|(_, e)| e))
    }
}

/// A `REMOVE` item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RemoveItem {
    /// `REMOVE x.p`.
    Prop(Slot, PropKey),
    /// `REMOVE x:L` or `REMOVE x IS L` (GD02): removes a label of a node.
    Label(Slot, Name),
}

/// A catalog-modifying statement, with absolute paths: parents are
/// resolved when it runs, so a statement can use an object an earlier
/// statement of the same list created.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CatalogOp {
    /// `CREATE SCHEMA`: the directories and the schema's name.
    CreateSchema(Vec<Box<str>>),
    /// `DROP SCHEMA`.
    DropSchema(Vec<Box<str>>),
    /// `CREATE [OR REPLACE] GRAPH`: the schema path and graph name, and its
    /// type.
    CreateGraph {
        path: Vec<Box<str>>,
        replace: bool,
        graph_type: GraphTypeOf,
    },
    /// `DROP GRAPH`.
    DropGraph(Vec<Box<str>>),
    /// `CREATE [OR REPLACE] GRAPH TYPE`.
    CreateGraphType {
        path: Vec<Box<str>>,
        replace: bool,
        source: GraphTypeSource,
    },
    /// `DROP GRAPH TYPE`.
    DropGraphType(Vec<Box<str>>),
}

/// The error of a catalog-modifying statement that fails with 42N11 (the
/// object exists), 42002 (a name resolves to nothing or to an object of
/// another kind) or G1000 (the object still has dependants): 42000, with
/// that error as its cause, as opengql/tck expects 42000 for each of them
/// (`Create1.feature`, `drop1.feature`). The pair follows the 42001 +
/// 51N26 pattern of an unsupported feature (`interfaces.md` "GQLSTATUS
/// codes"; DECISION 386 on rmp #52). Any other error is returned as it is.
pub(crate) fn catalog_failure(e: crate::error::Error) -> crate::error::Error {
    use crate::gqlstatus::codes;
    let what = match e.status() {
        s if s == codes::C42N11 => "the object already exists",
        s if s == codes::C42002 => "a name resolves to no object of the required kind",
        s if s == codes::CG1000 => "the object still has dependent objects",
        _ => return e,
    };
    let mut top = crate::error::Error::new(
        codes::C42000,
        format!("syntax error or access rule violation: {what}"),
    );
    if let Some(p) = e.position() {
        top = top.at(p);
    }
    top.caused_by(e)
}

/// The type of a graph being created.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GraphTypeOf {
    /// `ANY`: an open graph type (GG01).
    Open,
    /// A named graph type (GG02): its path.
    Named(Vec<Box<str>>),
    /// An inline specification (GG02, GG03).
    Inline(super::graph_type::GraphType),
}

/// The source of a graph type being created.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GraphTypeSource {
    /// `AS COPY OF` a named graph type: its path.
    Copy(Vec<Box<str>>),
    /// An inline specification (GG03).
    Inline(super::graph_type::GraphType),
}

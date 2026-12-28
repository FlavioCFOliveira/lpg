//! The planner (rmp #44; [TS-20] Planner, EXPLAIN): from a bound
//! [`Query`] to a tree of physical operators ([`Node`]) with estimated
//! rows, and the plan description EXPLAIN returns ([`Description`]).
//!
//! * **Logical and physical in one pass.** The bound form is already the
//!   logical pipeline (one part per statement); the planner lowers each
//!   part to operators and applies the rewrites while it does:
//!   - **predicate pushdown**: each conjunct of a pattern is placed right
//!     after the first operator that binds all its slots; one that reads
//!     only earlier slots runs before the pattern's first expansion;
//!   - **projection pushdown**: a projection computes only its items, and
//!     only the slots the result reads are returned;
//!   - **constant folding**: done by the binder ([`Expr::fold`]);
//!   - **index selection** ([`TS-18`], FR-IDX-001): on ONLINE indexes only
//!     (an index the snapshot sees POPULATING is ignored), an equality on
//!     a leading prefix of a range index's properties when the predicates
//!     compare its other properties too (rmp #478), then a point index
//!     for an equality with a point, then a range on a single-property
//!     range index, then a label lookup index; the predicate stays as a
//!     filter after the seek, so a seek only has to return a superset;
//!     an equality on every property of a range index is estimated by the
//!     index's group size, entries over distinct keys (rmp #143);
//!   - **join order**: [`join`].
//!   - **top-k** (rmp #164): a sort directly followed by `LIMIT` becomes
//!     one `Top` operator, a bounded heap of `OFFSET + LIMIT` rows
//!     (PostgreSQL `tuplesort_set_bound`, DuckDB `TopN`); any other page
//!     is a `Limit` that stops pulling its input once satisfied.
//! * **Estimates** read the TS-17 statistics: node counts per label, edge
//!   counts per `(label, type, direction)`, entry and distinct-key counts
//!   per index; 0.01 per equality and 0.1 per other predicate (TS-20),
//!   except an equality on every property of a range index with a
//!   distinct-key count, which keeps the index's group size.
//!
//! The plan description's fields (operator name, details, identifiers,
//! estimated rows, children; PROFILE adds measured counters) are Neo4j's
//! plan description (Cypher Manual, "Execution plans"; Bolt `PULL`
//! success `plan` and `profile`); Grafeo @ `3c23dbe`
//! `crates/grafeo-engine/src/query/optimizer/{cardinality,cost}.rs` and
//! miniGU @ `fc2ccf5` `minigu/gql/planner/src/optimizer` were studied.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md
//! [TS-18]: ../../../../docs/technical-spec/catalog-and-indexes.md

mod frame;
pub(crate) mod join;
pub(crate) mod path;
pub(crate) mod product;
#[cfg(test)]
mod tests;

pub(crate) use path::RepeatOp;
pub(crate) use product::{Inst, ProductOp};

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::aggregate::AggKind;
use super::bound::{
    CatalogOp, Combination, Dirs, GraphTypeSource, InsertPattern, PEdge, Part, PathExpr, Pattern,
    Project, Query, RemoveItem, Selector, SetItem, SlotNames, StatementKind, VarKind,
};
use super::expr::{CmpOp, Expr, Slot};
use crate::catalog::stats::StatKey;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::index::{Entity, SchemaDef, SchemaKind, State};
use crate::storage::graph::{IN, OUT, UND};
use crate::sync::Arc;
use crate::tx::Transaction;
use crate::types::Value;

/// An index seek.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Seek {
    /// Equality on the leading properties of a range index.
    Eq(Vec<Expr>),
    /// A range on a single-property range index: lower and upper bound,
    /// inclusive; the filter after the seek makes them exact.
    Range(Option<Expr>, Option<Expr>),
    /// Equality with a point, through a point index.
    Point(Expr),
}

/// A physical operator.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Op {
    /// The argument row: the outer row under an `Apply`, or one row of
    /// NULLs at the top.
    Argument,
    /// Evaluates the binding variable definitions of a procedure body, in
    /// order, once for each run of the body, and returns its rows (GP17).
    Define(Arc<[(Slot, Expr)]>),
    /// Every node of a graph.
    AllNodesScan { graph: usize, slot: Slot },
    /// The nodes of a label, through a label lookup index.
    LabelScan {
        graph: usize,
        slot: Slot,
        label: u64,
        index: u64,
    },
    /// The nodes an index seek finds.
    IndexSeek {
        graph: usize,
        slot: Slot,
        index: u64,
        label: u64,
        props: Vec<u64>,
        seek: Seek,
    },
    /// An expansion: from a bound node over its adjacency in the
    /// directions `dirs`, of one type or any; `into` checks a bound target.
    Expand {
        graph: usize,
        from: Slot,
        edge: Slot,
        to: Slot,
        dirs: Dirs,
        ty: Option<u64>,
        into: bool,
        bound_edge: bool,
    },
    /// A quantified step (rmp #199; [`path`]): its first child is its
    /// input, the second and third the plans of one iteration of its body
    /// from the entry node and from the exit node.
    Repeat(Box<RepeatOp>),
    /// A path pattern run by the path matcher ([`product`]).
    Product(Box<ProductOp>),
    /// The selection of a selective path pattern (rmp #200): over rows
    /// sorted by end nodes and path length, the rows of each pair of end
    /// nodes that `selector` keeps.
    Select {
        selector: Selector,
        ends: (Slot, Slot),
        path: Slot,
    },
    /// Keeps the rows for which every predicate is TRUE; a row is tested
    /// against them in order, up to the first that is not. Consecutive
    /// filters are one operator (rmp #382), as PostgreSQL's plan node holds
    /// a list of quals and DuckDB's `PhysicalFilter` a conjunction.
    Filter(Vec<Expr>),
    /// For each row of the first child, the rows of the second, run with
    /// that row as its argument. `optional`: a row with no match gives one
    /// row with `nulls` set to NULL.
    Apply { optional: bool, nulls: Vec<Slot> },
    /// Computes slots.
    Project(Vec<(Slot, Expr)>),
    /// Groups by keys and aggregates (blocking).
    Aggregate {
        keys: Vec<(Slot, Expr)>,
        aggs: Vec<(Slot, AggKind, bool, Expr)>,
        post: Vec<(Slot, Expr)>,
        having: Option<Expr>,
    },
    /// Removes duplicate rows over slots (blocking: it holds the seen
    /// keys).
    Distinct(Vec<Slot>),
    /// Sorts (blocking).
    Sort(Vec<(Expr, bool)>),
    /// `ORDER BY … [OFFSET o] LIMIT l` (rmp #164): the first `o + l` rows
    /// in sort order kept in a bounded heap (blocking), of which it returns
    /// those from `o`. `exhaustive` as for [`Op::Limit`] (it matters only
    /// for a bound of 0).
    Top {
        keys: Vec<(Expr, bool)>,
        offset: Option<Expr>,
        limit: Expr,
        exhaustive: bool,
    },
    /// `FOR slot IN source` (rmp #172): for each input row, one row per
    /// element of the list `source`, with the element in `slot`.
    /// `position`: the slot of its position, and that of the first one.
    Unwind {
        slot: Slot,
        source: Expr,
        position: Option<(Slot, i64)>,
    },
    /// Reads its whole input before it returns a row: between a part that
    /// reads and one that writes once per row (Neo4j's `Eager`).
    Eager,
    /// The rows of table `.0`, which the [`Op::Combine`] above fills.
    Table(usize),
    /// The rows of its operands combined from the left, with the columns of
    /// each copied into the result's.
    Combine {
        /// The operator between the operands. The equal rows of a
        /// `UNION DISTINCT` are removed by a [`Op::Distinct`] above.
        op: Combination,
        /// Per operand, which are the first inputs, the slots of its columns.
        operands: Vec<Vec<Slot>>,
        /// Per operand, the names of its variables ([`Part::Combine`]).
        names: Vec<SlotNames>,
        /// The slots of the result's columns.
        columns: Vec<Slot>,
        /// The last input fills this table first, which the operands read
        /// ([`Op::Table`]).
        table: Option<usize>,
    },
    /// `OFFSET` and `LIMIT` (rmp #164): skips `offset` rows, returns at
    /// most `limit` rows and then stops pulling its input, unless
    /// `exhaustive`: its input holds a write, which it reads to the end so
    /// that every write happens.
    Limit {
        offset: Option<Expr>,
        limit: Option<Expr>,
        exhaustive: bool,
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
    /// `[DETACH | NODETACH] DELETE`.
    Delete {
        graph: usize,
        detach: bool,
        items: Vec<Expr>,
    },
    /// Catalog-modifying statements.
    Catalog(Vec<CatalogOp>),
    /// A named procedure call (rmp #50), once per input row.
    ProcedureCall {
        routine: crate::proc::RoutineRef,
        args: Vec<Expr>,
        yields: Vec<(usize, Slot)>,
        graph: usize,
    },
    /// The result: the columns (none for a statement without result).
    Produce(Vec<(Box<str>, Slot)>),
}

/// A plan node: an operator, its inputs and its estimated rows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Node {
    /// The operator.
    pub(crate) op: Op,
    /// Its inputs.
    pub(crate) children: Vec<Node>,
    /// Estimated rows it produces.
    pub(crate) est: f64,
    /// The levels of the tree under and with this node.
    depth: usize,
}

/// A planned statement: its root, the subplans of its `EXISTS` and value
/// query subqueries, and the columns of its rows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan {
    /// The root.
    pub(crate) root: Node,
    /// The `EXISTS` and value query subplans, by index.
    pub(crate) subs: Vec<Node>,
    /// The column of each slot in the rows, which several may share
    /// ([`frame`]). The plan itself keeps the slots.
    pub(crate) columns: Vec<Slot>,
    /// The number of columns of a row.
    pub(crate) width: usize,
    /// The names of the slots, for plan descriptions.
    pub(crate) names: Vec<Box<str>>,
    /// Per subplan: whether a value query may run once per execution and
    /// its value be reused for every row ([`uncorrelated`], rmp #227).
    pub(crate) once: Vec<bool>,
    /// Its levels, at most [`MAX_PLAN_DEPTH`], each subplan counted under
    /// the operator that evaluates it.
    pub(crate) levels: usize,
    /// The paths of the late graphs ([`Query::late`]).
    pub(crate) late: Vec<crate::query::bound::Path>,
}

/// Selectivity of an equality (TS-20).
pub(crate) const EQ_SELECTIVITY: f64 = 0.01;
/// Selectivity of any other predicate (TS-20).
pub(crate) const OTHER_SELECTIVITY: f64 = 0.1;

/// The most levels of a plan, a subplan counted under the operator that
/// evaluates it, and of the plans of nested statements together (TS-20
/// Planner). Building, running and describing a plan recurse once per
/// level, so this bounds the stack they take, and [`REQUEST_STACK`] holds
/// it. A fixed bound rather than a check of the stack left (PostgreSQL
/// `check_stack_depth`, `src/backend/utils/misc/stack_depth.c` @
/// `6597017`): a statement is accepted or refused alike in every build.
pub(crate) const MAX_PLAN_DEPTH: usize = 4096;

/// The stack of the threads that run statements (`crate::api`, TS-02). The
/// kernel commits the pages a thread touches, so a shallow plan takes a few
/// of them. `query::exec::bounds_tests` measures that a plan of
/// [`MAX_PLAN_DEPTH`] levels leaves at least a quarter of it free.
pub(crate) const REQUEST_STACK: usize = 64 << 20;

/// The most pairs of edges the patterns of a statement check for being
/// distinct: those of one pattern of 256 edges (rmp #386). Each pair is a
/// predicate of the plan, whose memory is outside the cap (TS-08,
/// "Allowance of a statement"), and the time to order the edges of a pattern
/// grows with the cube of their number.
pub(crate) const MAX_EDGE_PAIRS: usize = 256 * 255 / 2;

/// The refusal of a statement whose plan passes [`MAX_PLAN_DEPTH`] or
/// [`MAX_EDGE_PAIRS`]: 42001, as the parser refuses a text that nests too
/// deeply.
pub(crate) fn too_complex() -> Error {
    Error::new(
        codes::C42001,
        format!(
            "invalid syntax: the statement is too complex (its plan has more than \
             {MAX_PLAN_DEPTH} levels or compares more than {MAX_EDGE_PAIRS} pairs of edges): \
             use fewer clauses, or fewer nodes and edges per pattern"
        ),
    )
}

impl Node {
    /// The operator `op` over `children`.
    pub(crate) fn new(op: Op, children: Vec<Node>, est: f64) -> Node {
        let depth = 1 + children.iter().map(|c| c.depth).max().unwrap_or(0);
        Node {
            op,
            children,
            est,
            depth,
        }
    }

    /// The plan itself while it keeps to [`MAX_PLAN_DEPTH`]. The planner
    /// asks after every operator that a clause or a pattern element adds,
    /// so that no plan that is deeper is ever walked.
    ///
    /// # Errors
    ///
    /// [`too_complex`].
    fn bounded(self) -> Result<Node, Error> {
        if self.depth > MAX_PLAN_DEPTH {
            return Err(too_complex());
        }
        Ok(self)
    }
}

/// Without recursion: a plan is dropped by whoever holds it last, such as
/// the application's thread that drops the database with its plan cache,
/// and that thread's stack may be small.
impl Drop for Node {
    fn drop(&mut self) {
        let mut rest = std::mem::take(&mut self.children);
        while let Some(mut n) = rest.pop() {
            rest.append(&mut n.children);
        }
    }
}

fn leaf(op: Op, est: f64) -> Node {
    Node::new(op, Vec::new(), est)
}

fn over(op: Op, input: Node, est: f64) -> Node {
    Node::new(op, vec![input], est)
}

/// A filter of `cur` by `preds`, in order; one operator with the filter
/// that `cur` already is, `cur` itself without predicates.
fn filter(mut cur: Node, preds: Vec<Expr>) -> Node {
    if preds.is_empty() {
        return cur;
    }
    let est = preds.iter().fold(cur.est, |est, e| {
        est * match e {
            Expr::Cmp(CmpOp::Eq, ..) => EQ_SELECTIVITY,
            _ => OTHER_SELECTIVITY,
        }
    });
    if let Op::Filter(all) = &mut cur.op {
        all.extend(preds);
        cur.est = est;
        return cur;
    }
    over(Op::Filter(preds), cur, est)
}

/// The statistics and indexes the planner reads, per graph.
pub(crate) struct Estimates {
    graphs: Vec<u64>,
    stats: std::collections::BTreeMap<StatKey, u64>,
    indexes: Vec<Vec<SchemaDef>>,
    /// Every statistic read, with its value, in order: what a cached plan
    /// depends on ([`PlanDeps`]).
    consulted: RefCell<Vec<(Consult, f64)>>,
}

/// A statistic the planner reads, by graph identifier ([`Consult::value`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Consult {
    Nodes {
        graph: u64,
        label: u64,
    },
    AllNodes {
        graph: u64,
    },
    Edges {
        graph: u64,
        label: Option<u64>,
        ty: Option<u64>,
        dir: u8,
    },
    GroupSize {
        graph: u64,
        index: u64,
    },
}

impl Consult {
    /// Its value under `stats`: what [`Estimates`] returns for it. A group
    /// size without a distinct-key count is NaN.
    pub(crate) fn value(&self, stats: &std::collections::BTreeMap<StatKey, u64>) -> f64 {
        match *self {
            Consult::Nodes { graph, label } => {
                *stats.get(&StatKey::Nodes { graph, label }).unwrap_or(&0) as f64
            }
            // The statistics hold no total; an unlabelled node is not
            // counted, so this is a lower bound for multi-labelled-free
            // graphs.
            Consult::AllNodes { graph: id } => stats
                .iter()
                .filter(|(k, _)| matches!(k, StatKey::Nodes { graph, .. } if *graph == id))
                .map(|(_, c)| *c as f64)
                .sum::<f64>()
                .max(1.0),
            Consult::Edges {
                graph: id,
                label,
                ty,
                dir,
            } => stats
                .iter()
                .filter(|(k, _)| match k {
                    StatKey::Edges {
                        graph,
                        label: l,
                        ty: t,
                        dir: d,
                    } => {
                        *graph == id
                            && *d == dir
                            && label.is_none_or(|x| x == *l)
                            && ty.is_none_or(|x| x == *t)
                    }
                    _ => false,
                })
                .map(|(_, c)| *c as f64)
                .sum(),
            Consult::GroupSize { graph, index } => {
                let get = |distinct| {
                    stats.get(&StatKey::Index {
                        graph,
                        index,
                        distinct,
                    })
                };
                match get(true) {
                    Some(&distinct) if distinct > 0 => {
                        *get(false).unwrap_or(&0) as f64 / distinct as f64
                    }
                    Some(_) => f64::INFINITY,
                    None => f64::NAN,
                }
            }
        }
    }
}

impl Estimates {
    /// The value of `c`, recorded as consulted.
    fn consult(&self, c: Consult) -> f64 {
        let v = c.value(&self.stats);
        self.consulted.borrow_mut().push((c, v));
        v
    }

    fn nodes(&self, g: usize, label: u64) -> f64 {
        self.consult(Consult::Nodes {
            graph: self.graphs[g],
            label,
        })
    }

    /// The estimate of every node of graph `g`: the sum of its label
    /// counts (the statistics hold no total; an unlabelled node is not
    /// counted, so this is a lower bound for multi-labelled-free graphs).
    fn all_nodes(&self, g: usize) -> f64 {
        self.consult(Consult::AllNodes {
            graph: self.graphs[g],
        })
    }

    /// Edges of type `ty` (any type for `None`) leaving (`dir` OUT) or
    /// entering (IN) nodes with `label` (any label for `None`).
    fn edges(&self, g: usize, label: Option<u64>, ty: Option<u64>, dir: u8) -> f64 {
        self.consult(Consult::Edges {
            graph: self.graphs[g],
            label,
            ty,
            dir,
        })
    }

    /// The average number of entries per key of index `index` of graph
    /// `g`: its entry count over its distinct-key count (TS-17), `None`
    /// without a distinct-key count. PostgreSQL's `1 / ndistinct`
    /// (`selfuncs.c` `var_eq_non_const`), Turso's average rows per distinct
    /// prefix (`optimizer/cost.rs` `estimate_rows_from_analyze_stats`) and
    /// Memgraph's `avg_group_size` estimate an indexed equality the same
    /// way (rmp #143 DECISION).
    fn group_size(&self, g: usize, index: u64) -> Option<f64> {
        let v = self.consult(Consult::GroupSize {
            graph: self.graphs[g],
            index,
        });
        v.is_finite().then_some(v)
    }
}

/// The planner of one statement.
struct Planner<'q> {
    q: &'q Query,
    est: Estimates,
    params: &'q [Value],
    /// The parameters whose values the planner read ([`Planner::known`]).
    sniffed: RefCell<Vec<usize>>,
    /// The tables of [`Op::Table`] given so far, one numbering for the
    /// statement.
    tables: std::cell::Cell<usize>,
    /// The engine, for the status of the request ([`Planner::check`]).
    engine: &'q crate::storage::engine::Engine,
}

/// What a plan depends on besides the bound query and the catalog (rmp
/// #220): the parameters whose values it read, and the statistics it read
/// with their values. A cached plan is reused only while those parameter
/// values are equal and no statistic has diverged
/// ([`crate::query::cache`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct PlanDeps {
    pub(crate) params: Vec<usize>,
    pub(crate) stats: Vec<(Consult, f64)>,
}

/// The slots that the parts planned so far bind, and the labels known for
/// the nodes in them (rmp #669): those that the patterns and filters before
/// required, whatever part wrote them. A copy of the variable, as `RETURN …
/// NEXT` makes, keeps them.
///
/// The labels are an input of the estimates only
/// ([`Planner::edge_probability`]); no predicate is added or dropped because
/// of them. The variable of an `OPTIONAL MATCH` can be NULL, and an earlier
/// part of the statement can have changed the labels of the node.
///
/// Kuzu keeps the labels of a node with its expression, so that every part of
/// a query estimates with them (R-KUZU @ `89f0263`
/// `src/planner/join_order/cardinality_estimator.cpp`, `nodeIDName2dom`;
/// studied, nothing copied).
#[derive(Debug, Clone, Default)]
pub(super) struct Bound {
    slots: BTreeSet<Slot>,
    labels: BTreeMap<Slot, BTreeSet<u64>>,
}

impl Bound {
    /// Whether `s` is bound.
    fn contains(&self, s: &Slot) -> bool {
        self.slots.contains(s)
    }

    /// Binds `s`; whether it was not bound.
    fn insert(&mut self, s: Slot) -> bool {
        self.slots.insert(s)
    }

    /// Binds every slot of `slots`.
    fn extend(&mut self, slots: impl IntoIterator<Item = Slot>) {
        self.slots.extend(slots);
    }

    /// Records that the node in `s` has `labels`.
    fn label(&mut self, s: Slot, labels: impl IntoIterator<Item = u64>) {
        let mut labels = labels.into_iter().peekable();
        if labels.peek().is_some() {
            self.labels.entry(s).or_default().extend(labels);
        }
    }

    /// Records the labels that the condition `e` requires.
    fn filtered(&mut self, e: &Expr) {
        match e {
            Expr::And(a, b) => {
                self.filtered(a);
                self.filtered(b);
            }
            Expr::Labels(x, t) => {
                if let Expr::Slot(s) = **x {
                    self.label(s, t.required().into_iter().flatten());
                }
            }
            _ => {}
        }
    }

    /// Records the labels of the variables that `items` copy.
    fn copied(&mut self, items: &[(Slot, Expr)]) {
        for (to, e) in items {
            if let Expr::Slot(from) = e
                && let Some(l) = self.labels.get(from).cloned()
            {
                self.label(*to, l);
            }
        }
    }
}

/// The labels a pattern requires of `slot`.
fn required_labels(preds: &[Expr], slot: Slot) -> Vec<Option<u64>> {
    visited(preds.len());
    preds
        .iter()
        .filter_map(|p| match p {
            Expr::Labels(x, t) if **x == Expr::Slot(slot) => Some(t.required()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// Counts `n` predicate visits of the planner (tests: rmp #171).
fn visited(n: usize) {
    #[cfg(test)]
    spy::PREDICATE_VISITS.with(|c| c.set(c.get() + n as u64));
    #[cfg(not(test))]
    let _ = n;
}

/// Test hooks of the planner.
#[cfg(test)]
pub(crate) mod spy {
    use std::cell::{Cell, RefCell};

    thread_local! {
        /// Predicates the planner examined: per node pattern, per readiness
        /// check (rmp #171).
        pub(crate) static PREDICATE_VISITS: Cell<u64> = const { Cell::new(0) };
        /// Status checks of the planner (rmp #386).
        pub(crate) static CHECKS: Cell<u64> = const { Cell::new(0) };
        /// The check, counted by [`CHECKS`], before which the planner stops
        /// its own request.
        pub(crate) static STOP_AT: Cell<Option<u64>> = const { Cell::new(None) };
        /// The pattern components ordered, with their orders (rmp #669).
        pub(crate) static ORDERED: RefCell<Vec<(super::join::Graph, super::join::Order)>> =
            const { RefCell::new(Vec::new()) };
    }
}

/// The predicates of one pattern, indexed once (rmp #171): for each slot,
/// the predicates that read it, in pattern order; and the predicates not
/// yet placed, with the count of their slots not yet bound.
///
/// Every per-node question of the planner (required labels, indexable
/// comparisons, selectivities) concerns only predicates that read that
/// node's slot, so it reads `of(slot)` instead of every predicate of the
/// pattern; a predicate becomes ready when its last slot is bound. Each
/// predicate is therefore visited a number of times proportional to the
/// slots it reads, not to the pattern's size, as PostgreSQL distributes
/// each restriction clause once to the relations it references
/// (`distribute_qual_to_rels`, R-PG @ `71e406c`
/// `src/backend/optimizer/plan/initsplan.c`). The subsets keep pattern
/// order, so every search returns what the scan of all predicates
/// returned and the plans are unchanged.
struct Preds {
    all: Vec<Expr>,
    by_slot: std::collections::HashMap<Slot, Vec<Expr>>,
    readers: std::collections::HashMap<Slot, Vec<usize>>,
    missing: Vec<usize>,
    placed: Vec<bool>,
    subquery: Vec<bool>,
}

impl Preds {
    fn new(all: &[Expr], bound: &Bound) -> Preds {
        let mut by_slot: std::collections::HashMap<Slot, Vec<Expr>> =
            std::collections::HashMap::new();
        let mut readers: std::collections::HashMap<Slot, Vec<usize>> =
            std::collections::HashMap::new();
        let mut missing = Vec::with_capacity(all.len());
        visited(all.len());
        for (i, e) in all.iter().enumerate() {
            let mut slots = e.slots();
            slots.sort_unstable();
            slots.dedup();
            missing.push(slots.iter().filter(|s| !bound.contains(s)).count());
            for s in slots {
                by_slot.entry(s).or_default().push(e.clone());
                readers.entry(s).or_default().push(i);
            }
        }
        Preds {
            subquery: all.iter().map(Expr::has_subquery).collect(),
            placed: vec![false; all.len()],
            all: all.to_vec(),
            by_slot,
            readers,
            missing,
        }
    }

    /// The predicates that read `slot`, in pattern order.
    fn of(&self, slot: Slot) -> &[Expr] {
        self.by_slot.get(&slot).map_or(&[], Vec::as_slice)
    }

    /// Records that `slot` is bound now (once).
    fn bind(&mut self, slot: Slot) {
        if let Some(rs) = self.readers.get(&slot) {
            visited(rs.len());
            for &i in rs {
                self.missing[i] = self.missing[i].saturating_sub(1);
            }
        }
    }

    /// The predicates not yet placed whose slots are all bound and that
    /// hold no subquery, in pattern order, now placed.
    fn take_ready(&mut self, candidates: &[usize]) -> Vec<Expr> {
        let mut ready: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&i| !self.placed[i] && !self.subquery[i] && self.missing[i] == 0)
            .collect();
        ready.sort_unstable();
        ready.dedup();
        for &i in &ready {
            self.placed[i] = true;
        }
        ready.into_iter().map(|i| self.all[i].clone()).collect()
    }

    /// The readers of `slots`: the predicates a binding of them can make
    /// ready.
    fn readers_of(&self, slots: &[Slot]) -> Vec<usize> {
        slots
            .iter()
            .filter_map(|s| self.readers.get(s))
            .flatten()
            .copied()
            .collect()
    }

    /// The access path of `slot` yields only nodes with `label` (a label
    /// scan): its label tests that `label` satisfies are placed without a
    /// filter, and a conjunction keeps only its other conjuncts (rmp
    /// #188). The scan reads the label lookup index as the snapshot sees
    /// it with the transaction's own changes applied
    /// ([`crate::tx::Transaction::index_scan_chunk`]), so the filter
    /// would read each scanned record again for nothing.
    fn assume_label(&mut self, slot: Slot, label: u64) {
        let Some(rs) = self.readers.get(&slot).cloned() else {
            return;
        };
        for i in rs {
            if self.placed[i] {
                continue;
            }
            if let Expr::Labels(x, t) = &self.all[i]
                && **x == Expr::Slot(slot)
            {
                match t.given(label) {
                    None => self.placed[i] = true,
                    Some(rest) if rest != *t => self.all[i] = Expr::Labels(x.clone(), rest),
                    Some(_) => {}
                }
            }
        }
    }

    /// The predicates not yet placed, in pattern order, now placed.
    fn rest(&mut self) -> Vec<Expr> {
        let out = (0..self.all.len())
            .filter(|&i| !self.placed[i])
            .map(|i| self.all[i].clone())
            .collect();
        self.placed.iter_mut().for_each(|p| *p = true);
        out
    }
}

/// Whether evaluating `e` reads no element record and cannot fail: a
/// comparison of slots, literals and parameters (identifier comparisons
/// such as the different-edges check), `IS NULL` of one, or `AND` / `OR`
/// of such. A comparison yields a truth value or NULL and never an error
/// ([`super::expr::compare`]), so moving such a filter ahead of others can
/// neither raise an error the original order did not nor hide a row.
/// These filters, and `Expand(Into)` steps, which read adjacency entries
/// but no record, go before the filters that read a record (rmp #187).
/// As DuckDB keeps a filter that can throw in the optimizer's order
/// (R-DDB @ `7d751a9` `src/execution/adaptive_filter.cpp`, `CanThrow`),
/// any other expression keeps its place.
fn record_free(e: &Expr) -> bool {
    let leaf = |x: &Expr| matches!(x, Expr::Slot(_) | Expr::Lit(_) | Expr::Param(_));
    match e {
        Expr::Cmp(_, a, b) => leaf(a) && leaf(b),
        Expr::IsNull(x, _) => leaf(x),
        Expr::And(a, b) | Expr::Or(a, b) => record_free(a) && record_free(b),
        _ => false,
    }
}

/// `(key, op, other side)` of a comparison of `slot`'s property, with the
/// operator as seen from the property side.
fn prop_cmp(p: &Expr, slot: Slot) -> Option<(u64, CmpOp, &Expr)> {
    let Expr::Cmp(op, a, b) = p else { return None };
    let is_prop = |e: &Expr| match e {
        Expr::Prop(x, k) if **x == Expr::Slot(slot) => k.token,
        _ => None,
    };
    if let Some(k) = is_prop(a) {
        return Some((k, *op, b));
    }
    let flip = match op {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        o => *o,
    };
    is_prop(b).map(|k| (k, flip, &**a))
}

impl Planner<'_> {
    /// Whether `e` can be evaluated before the pattern binds anything:
    /// it reads only `bound` slots and no subquery.
    fn independent(e: &Expr, bound: &Bound) -> bool {
        !e.has_subquery() && e.slots().iter().all(|s| bound.contains(s))
    }

    /// The value of a seek argument at plan time, when it is a literal or
    /// a parameter.
    fn known(&self, e: &Expr) -> Option<Value> {
        match e {
            Expr::Lit(v) => Some(v.clone()),
            Expr::Param(i) => {
                self.sniffed.borrow_mut().push(*i);
                self.params.get(*i).cloned()
            }
            _ => None,
        }
    }

    /// The cheapest access to the unbound node `slot` of graph `g` (module
    /// documentation), with its estimate.
    fn access(&self, g: usize, slot: Slot, preds: &[Expr], bound: &Bound) -> Node {
        let labels: Vec<u64> = required_labels(preds, slot).into_iter().flatten().collect();
        let absent_label = required_labels(preds, slot).iter().any(Option::is_none);
        let label_est = labels
            .iter()
            .map(|&l| self.est.nodes(g, l))
            .fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))));
        let base = if absent_label {
            0.0
        } else {
            label_est.unwrap_or_else(|| self.est.all_nodes(g))
        };
        visited(preds.len());
        let cmps: Vec<(u64, CmpOp, &Expr)> = preds
            .iter()
            .filter_map(|p| prop_cmp(p, slot))
            .filter(|(_, _, e)| Self::independent(e, bound))
            .collect();
        let online = self.est.indexes[g]
            .iter()
            .filter(|d| d.state == State::Online && d.entity == Entity::Node);
        let mut best: Option<Node> = None;
        let consider = |n: Node, best: &mut Option<Node>| {
            if best.as_ref().is_none_or(|b| n.est < b.est) {
                *best = Some(n);
            }
        };
        for d in online {
            if d.kind != SchemaKind::Lookup && !labels.contains(&d.token) {
                continue;
            }
            match d.kind {
                SchemaKind::Range => {
                    // The index has no entry for an element without one of
                    // its properties. A comparison with each of them drops
                    // such an element; without it the seek would lose rows.
                    if !d.props.iter().all(|p| cmps.iter().any(|c| c.0 == *p)) {
                        continue;
                    }
                    let mut eqs = Vec::new();
                    for &p in &d.props {
                        match cmps.iter().find(|(k, op, _)| *k == p && *op == CmpOp::Eq) {
                            Some((_, _, e)) => eqs.push((*e).clone()),
                            None => break,
                        }
                    }
                    if !eqs.is_empty() {
                        let est = self
                            .full_key_rows(g, d, eqs.len())
                            .unwrap_or_else(|| base * EQ_SELECTIVITY.powi(eqs.len() as i32));
                        consider(
                            leaf(
                                Op::IndexSeek {
                                    graph: g,
                                    slot,
                                    index: d.id,
                                    label: d.token,
                                    props: d.props.clone(),
                                    seek: Seek::Eq(eqs),
                                },
                                est,
                            ),
                            &mut best,
                        );
                    } else if d.props.len() == 1 {
                        let p = d.props[0];
                        let lo = cmps
                            .iter()
                            .find(|(k, op, _)| *k == p && matches!(op, CmpOp::Gt | CmpOp::Ge))
                            .map(|(_, _, e)| (*e).clone());
                        let hi = cmps
                            .iter()
                            .find(|(k, op, _)| *k == p && matches!(op, CmpOp::Lt | CmpOp::Le))
                            .map(|(_, _, e)| (*e).clone());
                        if lo.is_some() || hi.is_some() {
                            let n = usize::from(lo.is_some()) + usize::from(hi.is_some());
                            consider(
                                leaf(
                                    Op::IndexSeek {
                                        graph: g,
                                        slot,
                                        index: d.id,
                                        label: d.token,
                                        props: d.props.clone(),
                                        seek: Seek::Range(lo, hi),
                                    },
                                    base * OTHER_SELECTIVITY.powi(n as i32),
                                ),
                                &mut best,
                            );
                        }
                    }
                }
                SchemaKind::Point => {
                    let p = d.props[0];
                    if let Some((_, _, e)) = cmps.iter().find(|(k, op, e)| {
                        *k == p
                            && *op == CmpOp::Eq
                            && matches!(self.known(e), Some(Value::Point(_)))
                    }) {
                        consider(
                            leaf(
                                Op::IndexSeek {
                                    graph: g,
                                    slot,
                                    index: d.id,
                                    label: d.token,
                                    props: d.props.clone(),
                                    seek: Seek::Point((*e).clone()),
                                },
                                base * EQ_SELECTIVITY,
                            ),
                            &mut best,
                        );
                    }
                }
                SchemaKind::Lookup => {
                    for &l in &labels {
                        consider(
                            leaf(
                                Op::LabelScan {
                                    graph: g,
                                    slot,
                                    label: l,
                                    index: d.id,
                                },
                                self.est.nodes(g, l),
                            ),
                            &mut best,
                        );
                    }
                }
                _ => {}
            }
        }
        best.unwrap_or_else(|| leaf(Op::AllNodesScan { graph: g, slot }, self.est.all_nodes(g)))
    }

    /// The rows of an equality seek on the first `eqs` properties of the
    /// range index `d` of graph `g`, when they are all its properties and
    /// its statistics hold a distinct-key count: the index's group size.
    /// `None` otherwise, for the default selectivity (a prefix of a
    /// composite index has no distinct-key count of its own).
    fn full_key_rows(&self, g: usize, d: &SchemaDef, eqs: usize) -> Option<f64> {
        if eqs == d.props.len() {
            self.est.group_size(g, d.id)
        } else {
            None
        }
    }

    /// The smallest group size of an ONLINE range index of graph `g` on
    /// one of `labels` whose every property `cmps` compares with `=`, and
    /// that index's properties (rmp #143).
    fn indexed_group(
        &self,
        g: usize,
        labels: &[u64],
        cmps: &[(u64, CmpOp, &Expr)],
    ) -> Option<(f64, Vec<u64>)> {
        self.est.indexes[g]
            .iter()
            .filter(|d| {
                d.state == State::Online
                    && d.entity == Entity::Node
                    && d.kind == SchemaKind::Range
                    && labels.contains(&d.token)
                    && d.props
                        .iter()
                        .all(|p| cmps.iter().any(|(k, op, _)| k == p && *op == CmpOp::Eq))
            })
            .filter_map(|d| {
                self.full_key_rows(g, d, d.props.len())
                    .map(|rows| (rows, d.props.clone()))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// `n(v)` of an unbound node: its base estimate times the
    /// selectivities of the predicates that read only it. An equality on
    /// every property of an ONLINE range index with a distinct-key count
    /// takes the index's group size as the base instead of its default
    /// selectivity, as the seek of [`Planner::access`] does (rmp #143).
    ///
    /// A slot in `bound` has one value per input row, so a predicate may
    /// read it as it reads a parameter: `{id: x}` with `x` from a `FOR` or
    /// an earlier `MATCH` is a seek, as `access` plans it (rmp #527).
    /// PostgreSQL sizes such a scan with the join clauses its outer rows
    /// give a value (`get_baserel_parampathinfo`, R-PG @ `0fd30e2`
    /// `src/backend/optimizer/util/relnode.c`).
    fn node_estimate(&self, g: usize, slot: Slot, preds: &[Expr], bound: &Bound) -> f64 {
        let labels = required_labels(preds, slot);
        if labels.iter().any(Option::is_none) {
            return 0.0;
        }
        let labels: Vec<u64> = labels.into_iter().flatten().collect();
        let mut n = labels
            .iter()
            .map(|&l| self.est.nodes(g, l))
            .fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))))
            .unwrap_or_else(|| self.est.all_nodes(g));
        // Comparisons of the node's properties with values known before the
        // node: the equalities an index seek could take.
        visited(2 * preds.len());
        let cmps: Vec<(u64, CmpOp, &Expr)> = preds
            .iter()
            .filter_map(|p| prop_cmp(p, slot))
            .filter(|(_, _, e)| Self::independent(e, bound))
            .collect();
        let mut keyed: Vec<u64> = Vec::new();
        if let Some((rows, props)) = self.indexed_group(g, &labels, &cmps) {
            n = n.min(rows);
            keyed = props;
        }
        for p in preds {
            if matches!(p, Expr::Labels(..)) {
                continue;
            }
            if let Some((k, CmpOp::Eq, e)) = prop_cmp(p, slot)
                && keyed.contains(&k)
                && Self::independent(e, bound)
            {
                // Counted by the group size.
                continue;
            }
            if p.slots().iter().all(|s| *s == slot || bound.contains(s)) {
                n *= match p {
                    Expr::Cmp(CmpOp::Eq, ..) => EQ_SELECTIVITY,
                    _ => OTHER_SELECTIVITY,
                };
            }
        }
        n
    }

    /// `p(e)`: edges of its type between labelled endpoints over the
    /// product of the endpoint counts. An endpoint counts with the rarest of
    /// the labels that this pattern requires of it and of those known from
    /// the parts before ([`Bound`]), so that writing a known label again
    /// changes no estimate.
    fn edge_probability(
        &self,
        g: usize,
        e: &PEdge,
        pattern: &Pattern,
        preds: &Preds,
        bound: &Bound,
    ) -> f64 {
        if let Some(rep) = &e.rep {
            return self.rep_probability(g, rep);
        }
        let ty = match e.ty {
            Some(None) => return 0.0,
            Some(Some(t)) => Some(t),
            None => None,
        };
        let label_of = |n: usize| {
            let slot = pattern.nodes[n].slot;
            let mut labels = bound.labels.get(&slot).cloned().unwrap_or_default();
            labels.extend(required_labels(preds.of(slot), slot).into_iter().flatten());
            if labels.len() < 2 {
                return labels.pop_first();
            }
            labels
                .into_iter()
                .map(|l| (self.est.nodes(g, l), l))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, l)| l)
        };
        let (ls, ld) = (label_of(e.src), label_of(e.dst));
        let mut count = 0.0;
        if e.dirs.directed() > 0 {
            // An edge of either direction joins the pair either way.
            count += f64::from(e.dirs.directed())
                * match (ls, ld) {
                    (Some(l), _) => self.est.edges(g, Some(l), ty, OUT),
                    (None, Some(l)) => self.est.edges(g, Some(l), ty, IN),
                    (None, None) => self.est.edges(g, None, ty, OUT),
                };
        }
        if e.dirs.has(UND) {
            count += self.est.edges(g, ls.or(ld), ty, UND);
        }
        let n = |l: Option<u64>| l.map_or_else(|| self.est.all_nodes(g), |l| self.est.nodes(g, l));
        let denom = (n(ls) * n(ld)).max(1.0);
        count / denom
    }

    /// Plans a `MATCH` over `input`; `bound` holds the slots the input
    /// binds.
    ///
    /// # Errors
    ///
    /// [`too_complex`].
    fn pattern(
        &self,
        input: Node,
        g: usize,
        p: &Pattern,
        bound: &mut Bound,
    ) -> Result<Node, Error> {
        // The slots bound before the pattern: what a quantified step's
        // body may read besides its own.
        let outer = bound.clone();
        let mut preds = Preds::new(&p.predicates, bound);
        // Filters that read only the input go first.
        let mut cur = input;
        let all: Vec<usize> = (0..p.predicates.len()).collect();
        let ready = preds.take_ready(&all);
        cur = filter(cur, ready);
        // Components of the pattern, through an adjacency list of its
        // edges (rmp #171: one pass, not one scan of the edges per node).
        let mut adjacent: Vec<Vec<usize>> = vec![Vec::new(); p.nodes.len()];
        for e in &p.edges {
            adjacent[e.src].push(e.dst);
            adjacent[e.dst].push(e.src);
        }
        let mut comp = vec![usize::MAX; p.nodes.len()];
        let mut ncomp = 0;
        for start in 0..p.nodes.len() {
            if comp[start] != usize::MAX {
                continue;
            }
            let mut stack = vec![start];
            comp[start] = ncomp;
            while let Some(v) = stack.pop() {
                for &b in &adjacent[v] {
                    if comp[b] == usize::MAX {
                        comp[b] = ncomp;
                        stack.push(b);
                    }
                }
            }
            ncomp += 1;
        }
        let mut comp_members: Vec<Vec<usize>> = vec![Vec::new(); ncomp];
        // The position of each node in its component.
        let mut local_of = vec![0usize; p.nodes.len()];
        for (v, &c) in comp.iter().enumerate() {
            local_of[v] = comp_members[c].len();
            comp_members[c].push(v);
        }
        let mut comp_edges: Vec<Vec<usize>> = vec![Vec::new(); ncomp];
        for (i, e) in p.edges.iter().enumerate() {
            comp_edges[comp[e.src]].push(i);
        }
        for c in 0..ncomp {
            self.check()?;
            let members = std::mem::take(&mut comp_members[c]);
            let edges = std::mem::take(&mut comp_edges[c]);
            let local = |v: usize| local_of[v];
            let jg = join::Graph {
                nodes: members
                    .iter()
                    .map(|&v| {
                        if bound.contains(&p.nodes[v].slot) {
                            1.0
                        } else {
                            {
                                let slot = p.nodes[v].slot;
                                self.node_estimate(g, slot, preds.of(slot), bound)
                            }
                        }
                    })
                    .collect(),
                bound: members
                    .iter()
                    .map(|&v| bound.contains(&p.nodes[v].slot))
                    .collect(),
                edges: edges
                    .iter()
                    .map(|&e| {
                        let pe = &p.edges[e];
                        (
                            local(pe.src),
                            local(pe.dst),
                            self.edge_probability(g, pe, p, &preds, bound),
                        )
                    })
                    .collect(),
            };
            let order = join::order(&jg)
                .ok_or_else(|| super::expr::internal("a pattern component without a plan"))?;
            #[cfg(test)]
            spy::ORDERED.with_borrow_mut(|o| o.push((jg.clone(), order.clone())));
            let start = members[order.start];
            let start_slot = p.nodes[start].slot;
            if !bound.contains(&start_slot) {
                let acc = self.access(g, start_slot, preds.of(start_slot), bound);
                if let Op::LabelScan { label, .. } = acc.op {
                    preds.assume_label(start_slot, label);
                }
                cur = if matches!(cur.op, Op::Argument) {
                    acc
                } else {
                    let est = cur.est * acc.est;
                    let op = Op::Apply {
                        optional: false,
                        nulls: Vec::new(),
                    };
                    Node::new(op, vec![cur, acc], est).bounded()?
                };
                if bound.insert(start_slot) {
                    preds.bind(start_slot);
                }
            }
            // Cost-based order of a filter chain (rmp #187): the ready
            // filters that read no record are placed at once; those that
            // read one wait in `pending` while the next steps are
            // `Expand(Into)` (a check between bound nodes, which reads
            // adjacency entries and no record), and are placed before the
            // next expansion that binds a node and at the end of the
            // component. Filters commute with the checks: they read only
            // slots bound before, so the rows are the same; a filter after
            // a check evaluates a subset of the rows. They do not wait for a
            // quantified step, which can read records and whose predicates
            // can fail: a node that a filter drops must not fail the
            // statement (rmp #526).
            let mut pending: Vec<Expr> = Vec::new();
            let place = |cur: Node, ready: Vec<Expr>, pending: &mut Vec<Expr>| -> Node {
                let (free, reads): (Vec<Expr>, Vec<Expr>) =
                    ready.into_iter().partition(record_free);
                pending.extend(reads);
                filter(cur, free)
            };
            let ready = preds.take_ready(&preds.readers_of(&[start_slot]));
            cur = place(cur, ready, &mut pending);
            for step in &order.steps {
                let pe = &p.edges[edges[step.edge]];
                let from = members[step.from];
                let (dirs, to) = if from == pe.src {
                    (pe.dirs, pe.dst)
                } else {
                    (pe.dirs.flipped(), pe.src)
                };
                let (from_slot, to_slot) = (p.nodes[from].slot, p.nodes[to].slot);
                if pe.rep.is_some() || !(step.into || bound.contains(&to_slot)) {
                    cur = filter(cur, std::mem::take(&mut pending));
                }
                let est = cur.est
                    * jg.edges[step.edge].2
                    * if step.into { 1.0 } else { jg.nodes[local(to)] };
                let into = step.into || bound.contains(&to_slot);
                let mut newly = vec![pe.slot, to_slot];
                if let Some(rep) = &pe.rep {
                    cur = self.repeat_node(
                        cur,
                        g,
                        rep,
                        pe.slot,
                        (from_slot, to_slot),
                        into,
                        from == pe.src,
                        &outer,
                        est,
                        // A shortest path is chosen among all of them.
                        if rep.shortest.is_none() {
                            distinct_from(&p.predicates, pe.slot, bound)
                        } else {
                            Vec::new()
                        },
                    )?;
                    newly.extend(rep.groups.iter().map(|(_, s)| *s));
                } else {
                    cur = over(
                        Op::Expand {
                            graph: g,
                            from: from_slot,
                            edge: pe.slot,
                            to: to_slot,
                            dirs,
                            ty: pe.ty.flatten(),
                            into,
                            bound_edge: bound.contains(&pe.slot),
                        },
                        cur,
                        est,
                    );
                }
                if let Some(None) = pe.ty {
                    // An edge type no edge has: nothing matches.
                    cur = filter(cur, vec![Expr::Lit(Value::Bool(false))]);
                    cur.est = 0.0;
                }
                for &s in &newly {
                    if bound.insert(s) {
                        preds.bind(s);
                    }
                }
                let ready = preds.take_ready(&preds.readers_of(&newly));
                cur = place(cur, ready, &mut pending).bounded()?;
            }
            cur = filter(cur, pending).bounded()?;
        }
        for n in &p.nodes {
            bound.insert(n.slot);
        }
        for n in &p.nodes {
            let labels = required_labels(preds.of(n.slot), n.slot);
            bound.label(n.slot, labels.into_iter().flatten());
        }
        // Path values (rmp #201), once their parts are bound.
        cur = Self::path_values(cur, &p.paths, bound, Some(&mut preds));
        // Predicates with subqueries, last.
        let rest = preds.rest();
        cur = filter(cur, rest);
        // Selective path patterns (rmp #200), then the conjuncts that
        // follow their selection.
        cur = self.searches(cur, g, p, bound)?;
        filter(cur, p.post.clone()).bounded()
    }

    /// Plans the parts `parts` over `input`.
    ///
    /// # Errors
    ///
    /// [`too_complex`].
    fn parts(&self, mut cur: Node, parts: &[Part], bound: &mut Bound) -> Result<Node, Error> {
        let mut i = 0;
        // Items computed above the part before `parts[.0]` (`after_page`).
        let mut late: Option<(usize, Vec<(Slot, Expr)>)> = None;
        loop {
            if let Some((_, items)) = late.take_if(|(at, _)| *at == i) {
                let est = cur.est;
                cur = over(Op::Project(items), cur, est);
            }
            let Some(part) = parts.get(i) else { break };
            i += 1;
            self.check()?;
            cur = match part {
                Part::Match {
                    optional: false,
                    graph,
                    pattern,
                } => self.pattern(cur, *graph, pattern, bound)?,
                Part::Match {
                    optional: true,
                    graph,
                    pattern,
                } => {
                    let mut inner = bound.clone();
                    let right =
                        self.pattern(leaf(Op::Argument, 1.0), *graph, pattern, &mut inner)?;
                    let nulls: Vec<Slot> = inner.slots.difference(&bound.slots).copied().collect();
                    *bound = inner;
                    let est = cur.est * right.est.max(1.0);
                    let op = Op::Apply {
                        optional: true,
                        nulls,
                    };
                    Node::new(op, vec![cur, right], est)
                }
                Part::Define(items) => {
                    let est = cur.est;
                    over(Op::Define(items.as_slice().into()), cur, est)
                }
                Part::Filter(e) => {
                    bound.filtered(e);
                    let est = cur.est * OTHER_SELECTIVITY;
                    let mut n = filter(cur, vec![e.clone()]);
                    n.est = est;
                    n
                }
                Part::Project(pr) => {
                    let (n, now, items) = self.after_page(pr, &parts[i..], writes(&cur));
                    if !items.is_empty() {
                        late = Some((i + n, items));
                    }
                    self.project(cur, &now, bound)
                }
                Part::Sort(keys) => match parts.get(i) {
                    Some(Part::Page {
                        offset,
                        limit: Some(limit),
                    }) => {
                        i += 1;
                        let est = self.paged_estimate(cur.est, offset.as_ref(), Some(limit));
                        let exhaustive = writes(&cur);
                        over(
                            Op::Top {
                                keys: keys.clone(),
                                offset: offset.clone(),
                                limit: limit.clone(),
                                exhaustive,
                            },
                            cur,
                            est,
                        )
                    }
                    _ => {
                        let est = cur.est;
                        over(Op::Sort(keys.clone()), cur, est)
                    }
                },
                Part::For {
                    alias,
                    source,
                    position,
                } => {
                    bound.insert(*alias);
                    bound.extend(position.map(|(s, _)| s));
                    // Rows per input row: the list's length when it is
                    // known at plan time, else 10 (Neo4j's default for
                    // `UNWIND` of an unknown list, Cypher Manual
                    // "Execution plans", orientation only).
                    let per = match self.known(source) {
                        Some(Value::List(l)) => l.len() as f64,
                        Some(Value::Null) => 0.0,
                        _ => 10.0,
                    };
                    let est = cur.est * per;
                    over(
                        Op::Unwind {
                            slot: *alias,
                            source: source.clone(),
                            position: *position,
                        },
                        cur,
                        est,
                    )
                }
                Part::Page { offset, limit } => {
                    let est = self.paged_estimate(cur.est, offset.as_ref(), limit.as_ref());
                    let exhaustive = writes(&cur);
                    over(
                        Op::Limit {
                            offset: offset.clone(),
                            limit: limit.clone(),
                            exhaustive,
                        },
                        cur,
                        est,
                    )
                }
                Part::Nested {
                    optional,
                    parts,
                    nulls,
                } => self.nested(cur, *optional, parts, nulls, bound)?,
                Part::Combine {
                    op,
                    operands,
                    names,
                    columns,
                } => {
                    let mut n = self.combine(cur, *op, operands, columns, bound)?;
                    name_operands(&mut n, names);
                    n
                }
                Part::Insert { graph, pattern } => {
                    for n in &pattern.nodes {
                        bound.insert(n.slot);
                        bound.label(n.slot, n.labels.iter().filter_map(|l| l.token));
                    }
                    for e in &pattern.edges {
                        bound.insert(e.slot);
                    }
                    let est = cur.est;
                    over(
                        Op::Insert {
                            graph: *graph,
                            pattern: pattern.clone(),
                        },
                        cur,
                        est,
                    )
                }
                Part::Set { graph, items } => {
                    let est = cur.est;
                    over(
                        Op::Set {
                            graph: *graph,
                            items: items.clone(),
                        },
                        cur,
                        est,
                    )
                }
                Part::Remove { graph, items } => {
                    let est = cur.est;
                    over(
                        Op::Remove {
                            graph: *graph,
                            items: items.clone(),
                        },
                        cur,
                        est,
                    )
                }
                Part::Delete {
                    graph,
                    detach,
                    items,
                } => {
                    let est = cur.est;
                    over(
                        Op::Delete {
                            graph: *graph,
                            detach: *detach,
                            items: items.clone(),
                        },
                        cur,
                        est,
                    )
                }
                Part::Catalog(ops) => {
                    let est = cur.est;
                    over(Op::Catalog(ops.clone()), cur, est)
                }
                Part::Call {
                    routine,
                    args,
                    yields,
                    graph,
                } => {
                    bound.extend(yields.iter().map(|(_, s)| *s));
                    let est = cur.est;
                    over(
                        Op::ProcedureCall {
                            routine: routine.clone(),
                            args: args.clone(),
                            yields: yields.clone(),
                            graph: *graph,
                        },
                        cur,
                        est,
                    )
                }
            }
            .bounded()?;
        }
        Ok(cur)
    }

    /// Plans `parts` once per row of `cur` ([`Part::Nested`]).
    ///
    /// When they write, every row of `cur` is read before the first write and
    /// every write happens before the first row is returned, as for the write
    /// operators (TS-20): neither the clauses before nor those after see a
    /// part of the writes.
    #[inline(never)]
    fn nested(
        &self,
        cur: Node,
        optional: bool,
        parts: &[Part],
        nulls: &[Slot],
        bound: &mut Bound,
    ) -> Result<Node, Error> {
        let right = self.parts(leaf(Op::Argument, 1.0), parts, bound)?;
        let eager = writes(&right) && !matches!(cur.op, Op::Argument);
        let rows = cur.est;
        let cur = if eager {
            over(Op::Eager, cur, rows)
        } else {
            cur
        };
        let per = if optional {
            right.est.max(1.0)
        } else {
            right.est
        };
        let est = rows * per;
        let op = Op::Apply {
            optional,
            nulls: nulls.to_vec(),
        };
        let n = Node::new(op, vec![cur, right], est);
        Ok(if eager { over(Op::Eager, n, est) } else { n })
    }

    /// Plans a composite query ([`Part::Combine`]) as one operator. Its
    /// operands read the same rows: the argument row, or a table that holds the
    /// rows of `cur`.
    ///
    /// The equal rows of a `UNION DISTINCT` are removed above it, by a
    /// `Distinct` as Neo4j plans it.
    ///
    /// # Errors
    ///
    /// Those of the operands; [`too_complex`] for more than
    /// [`MAX_PLAN_DEPTH`] of them, as each adds slots to every row.
    #[inline(never)]
    fn combine(
        &self,
        cur: Node,
        op: Combination,
        operands: &[(Vec<Part>, Vec<Slot>)],
        columns: &[Slot],
        bound: &mut Bound,
    ) -> Result<Node, Error> {
        if operands.len() > MAX_PLAN_DEPTH {
            return Err(too_complex());
        }
        let (input, start) = match cur.op {
            Op::Argument | Op::Table(_) => (None, cur),
            _ => {
                let t = self.tables.get();
                self.tables.set(t + 1);
                let est = cur.est;
                (Some((t, cur)), leaf(Op::Table(t), est))
            }
        };
        let mut inputs = Vec::with_capacity(operands.len() + 1);
        let mut est = 0.0f64;
        // The labels that a column has in every operand.
        let mut labels: Vec<BTreeSet<u64>> = Vec::new();
        for (i, (parts, from)) in operands.iter().enumerate() {
            self.check()?;
            let mut inner = bound.clone();
            let n = self.parts(start.clone(), parts, &mut inner)?;
            let known = |s: &Slot| inner.labels.get(s).cloned().unwrap_or_default();
            if i == 0 {
                labels = from.iter().map(known).collect();
            } else {
                for (all, s) in labels.iter_mut().zip(from) {
                    let own = known(s);
                    all.retain(|l| own.contains(l));
                }
            }
            est = match op {
                _ if i == 0 => n.est,
                Combination::Union(_) => est + n.est,
                Combination::Otherwise => est.max(n.est),
                Combination::Except(_) => est,
                Combination::Intersect(_) => est.min(n.est),
            };
            inputs.push(n);
        }
        let table = input.map(|(t, n)| {
            inputs.push(n);
            t
        });
        let combine = Op::Combine {
            op,
            operands: operands.iter().map(|(_, s)| s.clone()).collect(),
            names: Vec::new(),
            columns: columns.to_vec(),
            table,
        };
        let mut node = Node::new(combine, inputs, est);
        if op == Combination::Union(false) {
            node = over(Op::Distinct(columns.to_vec()), node, est);
        }
        bound.extend(columns.iter().copied());
        for (s, l) in columns.iter().zip(labels) {
            bound.label(*s, l);
        }
        node.bounded()
    }

    /// The status check of the planner, at every clause and every pattern
    /// component (rmp #386): a statement may have thousands of them. One
    /// component is ordered without a check: [`MAX_EDGE_PAIRS`] bounds it.
    ///
    /// # Errors
    ///
    /// 25N14 once the request is cancelled, terminated or timed out.
    fn check(&self) -> Result<(), Error> {
        #[cfg(test)]
        {
            spy::CHECKS.with(|c| c.set(c.get() + 1));
            if spy::STOP_AT.get() == Some(spy::CHECKS.get())
                && let Some(s) = self.engine.status()
            {
                s.stop(crate::tx::status::Reason::Cancelled);
            }
        }
        Ok(self.engine.check_stopped()?)
    }

    /// The rows of a page of `input` rows: fewer by the offset, at most
    /// the limit, when they are known at plan time.
    fn paged_estimate(&self, input: f64, offset: Option<&Expr>, limit: Option<&Expr>) -> f64 {
        let count = |e: Option<&Expr>| match e.and_then(|e| self.known(e)) {
            Some(Value::Int(n)) if n >= 0 => Some(n as f64),
            _ => None,
        };
        let skipped = (input - count(offset).unwrap_or(0.0)).max(0.0);
        count(limit).map_or(skipped, |l| skipped.min(l))
    }

    /// Splits the projection `pr`, before the parts `rest`, around the `ORDER
    /// BY` and the page that follow it: the parts they take, `pr` without the
    /// items that are computed after them, and those items (rmp #523; TS-20
    /// Errors of a row). They are the items that can fail and that no sort key
    /// reads. A row outside the page is not in the result, so its items must
    /// not fail the statement; the rows of a sort without a page come before
    /// the first that fails. Neo4j 2026.09.0 computes them there (observed),
    /// and PostgreSQL its volatile ones and, with a `LIMIT`, the expensive
    /// ones (R-PG @ `9d8a5ab` `src/backend/optimizer/plan/planner.c`
    /// `make_sort_input_target`;
    /// studied, nothing copied). `DISTINCT` compares every item, so it moves
    /// none. `written`: the rows come from a write, which can have deleted the
    /// element of a property.
    fn after_page<'p>(
        &self,
        pr: &'p Project,
        rest: &[Part],
        written: bool,
    ) -> (usize, Cow<'p, Project>, Vec<(Slot, Expr)>) {
        let (n, keys): (usize, &[(Expr, bool)]) = match rest {
            [Part::Sort(k), Part::Page { .. }, ..] => (2, k),
            [Part::Sort(k), ..] => (1, k),
            [Part::Page { .. }, ..] => (1, &[]),
            _ => (0, &[]),
        };
        if n == 0 || pr.distinct {
            return (0, Cow::Borrowed(pr), Vec::new());
        }
        // A subquery of a sort key may read any item.
        if keys.iter().any(|(e, _)| e.has_subquery()) {
            return (0, Cow::Borrowed(pr), Vec::new());
        }
        let keys: Vec<Slot> = keys.iter().flat_map(|(e, _)| e.slots()).collect();
        let late = |(s, e): &(Slot, Expr)| {
            let sure = match e {
                Expr::Lit(_) | Expr::Param(_) | Expr::Slot(_) | Expr::SessionUser => true,
                Expr::Prop(x, _) => {
                    let element = |s: Slot| self.q.slots[s].kind != VarKind::Value;
                    !written && matches!(**x, Expr::Slot(s) if element(s))
                }
                _ => false,
            };
            !sure && !keys.contains(s)
        };
        let grouped = !pr.aggregates.is_empty() || pr.having.is_some();
        let from = if grouped { &pr.post } else { &pr.items };
        if !from.iter().any(late) {
            return (0, Cow::Borrowed(pr), Vec::new());
        }
        let mut now = pr.clone();
        let from = if grouped {
            &mut now.post
        } else {
            &mut now.items
        };
        let (items, kept) = std::mem::take(from).into_iter().partition(late);
        *from = kept;
        (n, Cow::Owned(now), items)
    }

    fn project(&self, cur: Node, pr: &Project, bound: &mut Bound) -> Node {
        bound.extend(pr.output.iter().copied());
        bound.copied(&pr.items);
        bound.copied(&pr.post);
        let mut node = if pr.aggregates.is_empty() && pr.having.is_none() {
            if pr.items.is_empty() {
                // Every item is computed after the page (`after_page`).
                return cur;
            }
            let est = cur.est;
            over(Op::Project(pr.items.clone()), cur, est)
        } else {
            let est = if pr.items.is_empty() { 1.0 } else { cur.est };
            over(
                Op::Aggregate {
                    keys: pr.items.clone(),
                    aggs: pr.aggregates.clone(),
                    post: pr.post.clone(),
                    having: pr.having.clone(),
                },
                cur,
                est,
            )
        };
        if pr.distinct {
            let est = node.est;
            node = over(Op::Distinct(pr.output.clone()), node, est);
        }
        node
    }
}

/// Plans the bound query `q` in `tx`; `params` are the statement's
/// parameter values (read only to choose a point index or an estimate).
/// The bench API's entry (`crate::bench`).
///
/// # Errors
///
/// Storage errors of the index definitions read; 42001 for a plan with too
/// many levels ([`MAX_PLAN_DEPTH`]).
#[cfg(feature = "bench")]
pub(crate) fn plan(q: &Query, tx: &mut Transaction, params: &[Value]) -> Result<Plan, Error> {
    Ok(plan_with_deps(q, tx, params)?.0)
}

/// Plans the bound query `q` in `tx`; `params` are the statement's
/// parameter values (read only to choose a point index or an estimate).
/// Returns the plan with what it depends on ([`PlanDeps`]).
///
/// # Errors
///
/// Storage errors of the index definitions read; 42001 for a plan with too
/// many levels ([`MAX_PLAN_DEPTH`]).
pub(crate) fn plan_with_deps(
    q: &Query,
    tx: &mut Transaction,
    params: &[Value],
) -> Result<(Plan, PlanDeps), Error> {
    let mut indexes = Vec::new();
    for &g in &q.graphs {
        indexes.push(tx.schema_defs(g)?);
    }
    let stats = tx.engine().core().catalog.stats().counts().clone();
    let p = Planner {
        q,
        est: Estimates {
            graphs: q.graphs.clone(),
            stats,
            indexes,
            consulted: RefCell::new(Vec::new()),
        },
        params,
        sniffed: RefCell::new(Vec::new()),
        tables: std::cell::Cell::new(0),
        engine: tx.engine(),
    };
    let mut bound = Bound::default();
    let body = p.parts(leaf(Op::Argument, 1.0), &q.parts, &mut bound)?;
    let est = body.est;
    let root = over(Op::Produce(q.columns.clone()), body, est);
    let mut subs = Vec::new();
    for sub in &p.q.subqueries {
        // The outer slots are bound in the subquery's argument row.
        let mut b = Bound {
            slots: (0..q.slots.len())
                .filter(|s| !sub_declares(sub, *s))
                .collect(),
            labels: bound.labels.clone(),
        };
        subs.push(p.parts(leaf(Op::Argument, 1.0), sub, &mut b)?);
    }
    let levels = levels(&root, 1, &subs, &mut vec![None; subs.len()])?;
    let mut sniffed = p.sniffed.take();
    sniffed.extend(&q.fixed);
    sniffed.sort_unstable();
    sniffed.dedup();
    let deps = PlanDeps {
        params: sniffed,
        stats: p.est.consulted.take(),
    };
    let (columns, width) = frame::columns(&root, &subs, q.slots.len());
    Ok((
        Plan {
            root,
            subs,
            columns,
            width,
            names: q.slots.iter().map(|s| s.name.clone()).collect(),
            once: (0..q.subqueries.len())
                .map(|i| uncorrelated(q, i))
                .collect(),
            levels,
            late: q.late.clone(),
        },
        deps,
    ))
}

/// The levels of the tree `n`, itself at level `at` of the statement's
/// plan, with each subplan of `subs` one level under the operator that
/// evaluates it. `heights` keeps the levels of each subplan: both plans of
/// the body of a quantified step evaluate the same ones, so nested
/// subqueries would otherwise double the visits at each step.
///
/// # Errors
///
/// [`too_complex`] past [`MAX_PLAN_DEPTH`].
fn levels(
    n: &Node,
    at: usize,
    subs: &[Node],
    heights: &mut [Option<usize>],
) -> Result<usize, Error> {
    if at > MAX_PLAN_DEPTH {
        return Err(too_complex());
    }
    let mut under = 0;
    if !subs.is_empty() {
        for (i, _) in subs_of(&n.op) {
            let Some(sub) = subs.get(i) else { continue };
            let h = match heights[i] {
                Some(h) if at + h > MAX_PLAN_DEPTH => return Err(too_complex()),
                Some(h) => h,
                None => levels(sub, at + 1, subs, heights)?,
            };
            heights[i] = Some(h);
            under = under.max(h);
        }
    }
    for c in &n.children {
        under = under.max(levels(c, at + 1, subs, heights)?);
    }
    Ok(1 + under)
}

/// Whether subquery `i` of `q` has the same value for every row of one
/// execution, so that a value query runs it once and reuses its value
/// (rmp #227): the statement only reads, so no row's write can change
/// what a later evaluation reads; the subquery reads no slot it does not
/// bind itself, nested subqueries included, so the argument row does not
/// matter; it calls no function that is not deterministic, writes
/// nothing and calls no procedure. PostgreSQL makes an `EXPR_SUBLINK`
/// subplan without parameters from the outer query an initplan, run at
/// most once per execution and only when its value is first needed (R-PG
/// @ `e4c395d` `src/backend/optimizer/plan/subselect.c:421-433`,
/// `src/backend/executor/nodeSubplan.c:1095-1138` `ExecSetParamPlan`);
/// it also keeps a subquery with volatile functions out of such sharing
/// (`subselect.c:968`, `contain_volatile_functions`).
fn uncorrelated(q: &Query, i: usize) -> bool {
    q.kind == StatementKind::Read
        && free_slots(q, i, 0).is_some_and(|f| f.iter().all(|s| q.constants.contains(s)))
}

/// The slots subquery `i` reads before binding them itself (its argument
/// row's), those of its nested subqueries included; `None` when it
/// writes, calls a procedure or a function that is not deterministic, or
/// nests deeper than the statement has subqueries. A read counts as bound
/// only when a part before it, or for a pattern its own part, binds the
/// slot ([`sub_declares`] over that prefix), so a projection that returns
/// an outer slot unchanged reads it.
fn free_slots(q: &Query, i: usize, depth: usize) -> Option<Vec<Slot>> {
    if depth > q.subqueries.len() {
        return None;
    }
    free_of(q, q.subqueries.get(i)?, depth)
}

/// The slots `parts` read before binding them ([`free_slots`]).
fn free_of(q: &Query, parts: &[Part], depth: usize) -> Option<Vec<Slot>> {
    /// The slots and subqueries a part's expressions read; `late` reads
    /// see the part's own bindings.
    #[derive(Default)]
    struct Reads {
        slots: Vec<(Slot, bool)>,
        subs: Vec<(usize, bool)>,
        pure: bool,
    }
    impl Reads {
        fn expr(&mut self, e: &Expr, late: bool) {
            let own = e.lets();
            e.walk(&mut |x| match x {
                Expr::Slot(s) if own.contains(s) => {}
                Expr::Slot(s) | Expr::Const(s) => self.slots.push((*s, late)),
                Expr::Exists(j) | Expr::ValueQuery(j, _) | Expr::TableQuery(j, _) => {
                    self.subs.push((*j, late));
                }
                Expr::Call(f, args) if !super::functions::deterministic(*f, args) => {
                    self.pure = false;
                }
                _ => {}
            });
        }
        fn pattern(&mut self, p: &Pattern) {
            for n in &p.nodes {
                if n.bound {
                    self.slots.push((n.slot, true));
                }
            }
            for e in &p.edges {
                if e.bound {
                    self.slots.push((e.slot, true));
                }
                if let Some(r) = &e.rep {
                    self.pattern(&r.body);
                }
            }
            for x in p.predicates.iter().chain(&p.post) {
                self.expr(x, true);
            }
            for (_, parts) in &p.paths {
                for s in parts {
                    self.slots.push((*s, true));
                }
            }
            for sp in &p.searches {
                self.pattern(&sp.pattern);
                if let Some(p) = &sp.product {
                    p.expr.walk(&mut |e| {
                        for c in e.checks() {
                            self.expr(&c.expr, true);
                        }
                        // A variable an earlier part bound is a join.
                        if let PathExpr::Node { slot: Some(s), .. }
                        | PathExpr::Edge { slot: Some(s), .. } = e
                        {
                            self.slots.push((*s, true));
                        }
                    });
                }
                match &sp.selector {
                    Selector::Any(x) | Selector::Shortest(x) | Selector::ShortestGroups(x) => {
                        self.expr(x, true);
                    }
                    Selector::All | Selector::AllShortest | Selector::AnyShortest => {}
                }
                self.slots.push((sp.ends.0, true));
                self.slots.push((sp.ends.1, true));
            }
        }
    }
    let mut free = Vec::new();
    for (at, part) in parts.iter().enumerate() {
        let mut r = Reads {
            pure: true,
            ..Reads::default()
        };
        match part {
            Part::Match { pattern, .. } => r.pattern(pattern),
            // A definition may read the ones before it.
            Part::Define(items) => items.iter().for_each(|(_, x)| r.expr(x, true)),
            Part::Filter(x) => r.expr(x, false),
            Part::Project(pr) => {
                for (_, x) in &pr.items {
                    r.expr(x, false);
                }
                for a in &pr.aggregates {
                    r.expr(&a.3, false);
                }
                for (_, x) in &pr.post {
                    r.expr(x, true);
                }
                if let Some(h) = &pr.having {
                    r.expr(h, true);
                }
            }
            Part::Sort(keys) => {
                for (x, _) in keys {
                    r.expr(x, false);
                }
            }
            Part::For { source, .. } => r.expr(source, false),
            Part::Page { offset, limit } => {
                for x in offset.iter().chain(limit) {
                    r.expr(x, false);
                }
            }
            Part::Nested { parts, .. } => {
                for s in free_of(q, parts, depth)? {
                    r.slots.push((s, false));
                }
            }
            Part::Combine { operands, .. } => {
                for (parts, columns) in operands {
                    for s in free_of(q, parts, depth)? {
                        r.slots.push((s, false));
                    }
                    for s in columns {
                        if !sub_declares(parts, *s) {
                            r.slots.push((*s, false));
                        }
                    }
                }
            }
            Part::Insert { .. }
            | Part::Set { .. }
            | Part::Remove { .. }
            | Part::Delete { .. }
            | Part::Catalog(_)
            | Part::Call { .. } => return None,
        }
        if !r.pure {
            return None;
        }
        let bound =
            |s: Slot, late: bool| sub_declares(if late { &parts[..=at] } else { &parts[..at] }, s);
        for (s, late) in r.slots {
            if !bound(s, late) && !free.contains(&s) {
                free.push(s);
            }
        }
        for (j, late) in r.subs {
            for s in free_slots(q, j, depth + 1)? {
                if !bound(s, late) && !free.contains(&s) {
                    free.push(s);
                }
            }
        }
    }
    Some(free)
}

/// Whether the subtree `n` writes: an `INSERT`, `SET`, `REMOVE` or `DELETE`, or a
/// call of a read-write procedure. A page over it reads its input to the
/// end (Neo4j's `ExhaustiveLimit`; Memgraph plans an `Accumulate` before a
/// result over writes), so `LIMIT` never cuts a write.
fn writes(n: &Node) -> bool {
    let own = match &n.op {
        Op::Insert { .. }
        | Op::Set { .. }
        | Op::Remove { .. }
        | Op::Delete { .. }
        | Op::Catalog(_) => true,
        Op::ProcedureCall { routine, .. } => routine.get().mode() == crate::proc::Mode::ReadWrite,
        _ => false,
    };
    own || n.children.iter().any(writes)
}

/// Whether a subquery declares `slot` (a node or edge of one of its
/// patterns that is not bound outside).
fn sub_declares(parts: &[Part], slot: Slot) -> bool {
    parts.iter().any(|p| match p {
        Part::Match { pattern, .. } => pattern_declares(pattern, slot),
        Part::Define(items) => items.iter().any(|(s, _)| *s == slot),
        // A grouping may hold keys that are not columns.
        Part::Project(pr) => {
            pr.output.contains(&slot)
                || pr.aggregates.iter().any(|a| a.0 == slot)
                || pr.items.iter().chain(&pr.post).any(|i| i.0 == slot)
        }
        Part::For {
            alias, position, ..
        } => *alias == slot || position.is_some_and(|(s, _)| s == slot),
        Part::Call { yields, .. } => yields.iter().any(|(_, s)| *s == slot),
        Part::Nested { parts, .. } => sub_declares(parts, slot),
        Part::Combine {
            operands, columns, ..
        } => columns.contains(&slot) || operands.iter().any(|(p, _)| sub_declares(p, slot)),
        _ => false,
    })
}

/// The slots of `bound` whose edges `preds` keep apart from those of the walk
/// `walk` ([`Func::EdgesDisjoint`]).
fn distinct_from(preds: &[Expr], walk: Slot, bound: &Bound) -> Vec<Slot> {
    let other = |e: &Expr| match e {
        Expr::Call(super::functions::Func::EdgesDisjoint, args) => match args[..] {
            [Expr::Slot(a), Expr::Slot(b)] if b == walk => Some(a),
            [Expr::Slot(a), Expr::Slot(b)] if a == walk => Some(b),
            _ => None,
        },
        _ => None,
    };
    let mut out: Vec<Slot> = preds.iter().filter_map(other).collect();
    out.retain(|s| *s != walk && bound.contains(s));
    out
}

/// Whether a pattern declares `slot`: a node or edge it does not join, a
/// slot of a quantified step (its walk, its group variables, its body's
/// elements), a path value, or a slot of a selective path pattern.
fn pattern_declares(p: &Pattern, slot: Slot) -> bool {
    p.nodes.iter().any(|n| n.slot == slot && !n.bound)
        || p.edges.iter().any(|e| {
            (e.slot == slot && !e.bound)
                || e.rep.as_ref().is_some_and(|r| {
                    r.groups.iter().any(|(_, g)| *g == slot) || pattern_declares(&r.body, slot)
                })
        })
        || p.paths.iter().any(|(s, _)| *s == slot)
        || p.searches.iter().any(|sp| {
            sp.path == slot
                || pattern_declares(&sp.pattern, slot)
                || sp.product.as_ref().is_some_and(|p| p.declares(slot))
        })
}

impl Plan {
    /// The URIs of the external object references (GH01) of the plan's
    /// catalog-modifying statements.
    pub(crate) fn external_types(&self) -> impl Iterator<Item = &str> {
        let mut out = Vec::new();
        let mut nodes = vec![&self.root];
        while let Some(n) = nodes.pop() {
            nodes.extend(n.children.iter().rev());
            let Op::Catalog(ops) = &n.op else { continue };
            out.extend(ops.iter().filter_map(|op| match op {
                CatalogOp::CreateGraphType {
                    source: GraphTypeSource::External(uri),
                    ..
                } => Some(&**uri),
                _ => None,
            }));
        }
        out.into_iter()
    }
}

/// A plan for catalog-modifying statements.
pub(crate) fn plan_catalog(ops: &[CatalogOp]) -> Plan {
    let root = over(
        Op::Produce(Vec::new()),
        leaf(Op::Catalog(ops.to_vec()), 0.0),
        0.0,
    );
    Plan {
        levels: root.depth,
        root,
        subs: Vec::new(),
        columns: Vec::new(),
        width: 0,
        names: Vec::new(),
        once: Vec::new(),
        late: Vec::new(),
    }
}

/// One node of a plan description (TS-20 "EXPLAIN and PROFILE",
/// "Result").
///
/// A description has as many levels as the plan, up to several thousand for
/// a statement of as many clauses. Its own `Drop`, `Clone`, `PartialEq` and
/// `Debug` (the nodes in pre-order, each with its level) use no recursion;
/// a caller that walks `children` by recursion needs a stack to match.
pub struct Description {
    /// The operator name (Neo4j's where Neo4j has the operator).
    pub name: String,
    /// Details: index, direction, types, labels, expressions.
    pub details: String,
    /// The variables it binds or reads.
    pub identifiers: Vec<String>,
    /// Estimated rows.
    pub estimated_rows: f64,
    /// PROFILE's measured counters; `None` for EXPLAIN.
    pub profile: Option<super::exec::profile::ProfileStats>,
    /// Its inputs.
    pub children: Vec<Description>,
}

impl Description {
    /// The nodes in pre-order, each with its level from 0.
    fn preorder(&self) -> impl Iterator<Item = (usize, &Description)> {
        let mut rest = vec![(0, self)];
        std::iter::from_fn(move || {
            let (level, d) = rest.pop()?;
            rest.extend(d.children.iter().rev().map(|c| (level + 1, c)));
            Some((level, d))
        })
    }
}

impl Drop for Description {
    fn drop(&mut self) {
        let mut rest = std::mem::take(&mut self.children);
        while let Some(mut d) = rest.pop() {
            rest.append(&mut d.children);
        }
    }
}

impl Clone for Description {
    fn clone(&self) -> Description {
        let nodes: Vec<&Description> = self.preorder().map(|(_, d)| d).collect();
        // From the last node to the first: a node's copied children are then
        // the last copies made, its first child on top.
        let mut copies: Vec<Description> = Vec::new();
        for d in nodes.into_iter().rev() {
            let children = copies
                .drain(copies.len() - d.children.len()..)
                .rev()
                .collect();
            copies.push(Description {
                name: d.name.clone(),
                details: d.details.clone(),
                identifiers: d.identifiers.clone(),
                estimated_rows: d.estimated_rows,
                profile: d.profile,
                children,
            });
        }
        copies.pop().expect("the copy of the root")
    }
}

impl PartialEq for Description {
    fn eq(&self, other: &Description) -> bool {
        // Two trees with the same number of children at every node of the
        // pre-order have the same shape.
        self.preorder()
            .zip(other.preorder())
            .all(|((_, a), (_, b))| {
                a.name == b.name
                    && a.details == b.details
                    && a.identifiers == b.identifiers
                    && a.estimated_rows == b.estimated_rows
                    && a.profile == b.profile
                    && a.children.len() == b.children.len()
            })
    }
}

impl std::fmt::Debug for Description {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        /// One node, without its children.
        struct Level<'a>(usize, &'a Description);
        impl std::fmt::Debug for Level<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let Level(level, d) = self;
                f.debug_struct("Description")
                    .field("level", level)
                    .field("name", &d.name)
                    .field("details", &d.details)
                    .field("identifiers", &d.identifiers)
                    .field("estimated_rows", &d.estimated_rows)
                    .field("profile", &d.profile)
                    .finish()
            }
        }
        f.debug_list()
            .entries(self.preorder().map(|(level, d)| Level(level, d)))
            .finish()
    }
}

/// The name of the description node that holds an `EXISTS` or value query
/// subplan under the operator that evaluates it (rmp #182, #198).
pub(crate) const SUBPLAN: &str = "SubPlan";

/// PROFILE's statistics for a plan description: those of each operator,
/// in the order the operators were built (the root's in pre-order, then
/// each subplan's), and those of each subplan's evaluations.
#[derive(Clone, Copy)]
pub(crate) struct Measured<'a> {
    pub(crate) ops: &'a [super::exec::profile::ProfileStats],
    pub(crate) subs: &'a [super::exec::profile::ProfileStats],
}

/// The operators of the tree `n`.
fn count(n: &Node) -> usize {
    1 + n.children.iter().map(count).sum::<usize>()
}

impl Plan {
    /// The operators of the statement, those of its subplans included.
    pub(crate) fn operators(&self) -> usize {
        count(&self.root) + self.subs.iter().map(count).sum::<usize>()
    }

    /// The plan description of EXPLAIN.
    pub(crate) fn describe(&self) -> Description {
        self.describe_measured(None)
    }

    /// The plan description, with PROFILE's statistics when given.
    ///
    /// Each `EXISTS` subplan is a child of the operator whose expressions
    /// evaluate it, after its inputs: a [`SUBPLAN`] node, details
    /// `Exists(i)` (`Value(i)` for a value query expression, rmp #198),
    /// whose only child is the subplan's root (rmp #182; as
    /// PostgreSQL's EXPLAIN lists a `SubPlan` under the node that runs it,
    /// R-PG @ `71e406c` `src/backend/commands/explain.c` `ExplainSubPlans`,
    /// and Neo4j nests an `EXISTS` subquery's plan under its operator). Its
    /// counters are the subplan's evaluations (`calls`) and those that
    /// found a row (`rows`; for a value query, those that returned its one
    /// row); the work of each evaluation is in the
    /// subplan's own operators, and none of it in the evaluating
    /// operator's. A subplan that several operators evaluate, as both plans
    /// of the body of a quantified step do, is shown under the first of them
    /// only (rmp #382), as PostgreSQL does (`explain.c`, `printed_subplans`):
    /// its counters are those of all its evaluations.
    pub(crate) fn describe_measured(&self, measured: Option<Measured<'_>>) -> Description {
        // Of the subplans not yet described: each is described once.
        let mut starts = Vec::with_capacity(self.subs.len());
        let mut next = count(&self.root);
        for s in &self.subs {
            starts.push(Some(next));
            next += count(s);
        }
        let mut at = 0;
        let mut names = self.names.clone();
        self.describe_node(&self.root, &mut names, &mut at, &mut starts, measured)
    }

    fn describe_node(
        &self,
        n: &Node,
        names: &mut Vec<Box<str>>,
        at: &mut usize,
        starts: &mut [Option<usize>],
        measured: Option<Measured<'_>>,
    ) -> Description {
        let mut d = describe(n, names);
        d.profile = measured.map(|m| m.ops.get(*at).copied().unwrap_or_default());
        *at += 1;
        d.children.reserve_exact(n.children.len());
        for (i, c) in n.children.iter().enumerate() {
            rename(n, i, names);
            d.children
                .push(self.describe_node(c, names, at, starts, measured));
        }
        self.describe_subs(n, names, &mut d, starts, measured);
        d
    }

    /// Adds the subplans of the expressions of `n` to its description. A
    /// function of its own keeps the stack of [`Plan::describe_node`], one
    /// frame per level, small.
    #[inline(never)]
    fn describe_subs(
        &self,
        n: &Node,
        names: &mut Vec<Box<str>>,
        d: &mut Description,
        starts: &mut [Option<usize>],
        measured: Option<Measured<'_>>,
    ) {
        for (i, kind) in subs_of(&n.op) {
            let (Some(sub), Some(mut sub_at)) =
                (self.subs.get(i), starts.get_mut(i).and_then(Option::take))
            else {
                continue;
            };
            d.children.push(Description {
                name: SUBPLAN.to_owned(),
                details: format!("{kind}({i})"),
                identifiers: Vec::new(),
                estimated_rows: sub.est,
                profile: measured.map(|m| m.subs.get(i).copied().unwrap_or_default()),
                children: vec![self.describe_node(sub, names, &mut sub_at, starts, measured)],
            });
        }
    }
}

/// Calls `f` on every expression of `op`.
fn op_exprs<'a>(op: &'a Op, f: &mut dyn FnMut(&'a Expr)) {
    match op {
        Op::IndexSeek { seek, .. } => match seek {
            Seek::Eq(es) => es.iter().for_each(&mut *f),
            Seek::Range(lo, hi) => lo.iter().chain(hi).for_each(&mut *f),
            Seek::Point(e) => f(e),
        },
        Op::Filter(es) => es.iter().for_each(&mut *f),
        Op::Unwind { source: e, .. } => f(e),
        Op::Select { selector, .. } => match selector {
            Selector::Any(e) | Selector::Shortest(e) | Selector::ShortestGroups(e) => f(e),
            Selector::All | Selector::AllShortest | Selector::AnyShortest => {}
        },
        Op::Product(p) => p.exprs(f),
        Op::Project(items) => items.iter().for_each(|(_, e)| f(e)),
        Op::Define(items) => items.iter().for_each(|(_, e)| f(e)),
        Op::Aggregate {
            keys,
            aggs,
            post,
            having,
        } => {
            keys.iter().chain(post).for_each(|(_, e)| f(e));
            aggs.iter().for_each(|(_, _, _, e)| f(e));
            having.iter().for_each(&mut *f);
        }
        Op::Sort(keys) => keys.iter().for_each(|(e, _)| f(e)),
        Op::Top {
            keys,
            offset,
            limit,
            ..
        } => {
            keys.iter().for_each(|(e, _)| f(e));
            offset.iter().for_each(&mut *f);
            f(limit);
        }
        Op::Limit { offset, limit, .. } => offset.iter().chain(limit).for_each(&mut *f),
        Op::Insert { pattern, .. } => {
            for n in &pattern.nodes {
                n.props.iter().for_each(|(_, e)| f(e));
            }
            for e in &pattern.edges {
                e.props.iter().for_each(|(_, x)| f(x));
            }
        }
        Op::Set { items, .. } => {
            for i in items {
                match i {
                    SetItem::Prop(_, _, e) => f(e),
                    SetItem::All(_, ps) => ps.iter().for_each(|(_, e)| f(e)),
                    SetItem::Label(..) => {}
                }
            }
        }
        Op::Delete { items, .. } => items.iter().for_each(&mut *f),
        Op::ProcedureCall { args, .. } => args.iter().for_each(&mut *f),
        Op::Argument
        | Op::AllNodesScan { .. }
        | Op::LabelScan { .. }
        | Op::Expand { .. }
        | Op::Repeat(_)
        | Op::Apply { .. }
        | Op::Eager
        | Op::Table(_)
        | Op::Combine { .. }
        | Op::Distinct(_)
        | Op::Remove { .. }
        | Op::Catalog(_)
        | Op::Produce(_) => {}
    }
}

/// The expressions that `op` evaluates.
fn op_exprs_of(op: &Op) -> Vec<&Expr> {
    let mut out = Vec::new();
    op_exprs(op, &mut |e| out.push(e));
    out
}

/// [`op_exprs`], to change them.
fn op_exprs_mut(op: &mut Op, f: &mut dyn FnMut(&mut Expr)) {
    match op {
        Op::IndexSeek { seek, .. } => match seek {
            Seek::Eq(es) => es.iter_mut().for_each(&mut *f),
            Seek::Range(lo, hi) => lo.iter_mut().chain(hi).for_each(&mut *f),
            Seek::Point(e) => f(e),
        },
        Op::Filter(es) => es.iter_mut().for_each(&mut *f),
        Op::Unwind { source: e, .. } => f(e),
        Op::Select { selector, .. } => match selector {
            Selector::Any(e) | Selector::Shortest(e) | Selector::ShortestGroups(e) => f(e),
            Selector::All | Selector::AllShortest | Selector::AnyShortest => {}
        },
        Op::Product(p) => p.exprs_mut(f),
        Op::Project(items) => items.iter_mut().for_each(|(_, e)| f(e)),
        Op::Define(items) => {
            let mut own = items.to_vec();
            own.iter_mut().for_each(|(_, e)| f(e));
            *items = own.into();
        }
        Op::Aggregate {
            keys,
            aggs,
            post,
            having,
        } => {
            keys.iter_mut().chain(post).for_each(|(_, e)| f(e));
            aggs.iter_mut().for_each(|(_, _, _, e)| f(e));
            having.iter_mut().for_each(&mut *f);
        }
        Op::Sort(keys) => keys.iter_mut().for_each(|(e, _)| f(e)),
        Op::Top {
            keys,
            offset,
            limit,
            ..
        } => {
            keys.iter_mut().for_each(|(e, _)| f(e));
            offset.iter_mut().for_each(&mut *f);
            f(limit);
        }
        Op::Limit { offset, limit, .. } => offset.iter_mut().chain(limit).for_each(&mut *f),
        Op::Insert { pattern, .. } => {
            for n in &mut pattern.nodes {
                n.props.iter_mut().for_each(|(_, e)| f(e));
            }
            for e in &mut pattern.edges {
                e.props.iter_mut().for_each(|(_, x)| f(x));
            }
        }
        Op::Set { items, .. } => {
            for i in items {
                match i {
                    SetItem::Prop(_, _, e) => f(e),
                    SetItem::All(_, ps) => ps.iter_mut().for_each(|(_, e)| f(e)),
                    SetItem::Label(..) => {}
                }
            }
        }
        Op::Delete { items, .. } => items.iter_mut().for_each(&mut *f),
        Op::ProcedureCall { args, .. } => args.iter_mut().for_each(&mut *f),
        Op::Argument
        | Op::AllNodesScan { .. }
        | Op::LabelScan { .. }
        | Op::Expand { .. }
        | Op::Repeat(_)
        | Op::Apply { .. }
        | Op::Eager
        | Op::Table(_)
        | Op::Combine { .. }
        | Op::Distinct(_)
        | Op::Remove { .. }
        | Op::Catalog(_)
        | Op::Produce(_) => {}
    }
}

/// The subplans the expressions of `op` evaluate, by index, ascending,
/// each with its kind: `Exists` or `Value` (a value query expression).
pub(crate) fn subs_of(op: &Op) -> Vec<(usize, &'static str)> {
    let mut out = std::collections::BTreeMap::new();
    op_exprs(op, &mut |e| {
        e.walk(&mut |x| match x {
            Expr::Exists(i) => {
                out.insert(*i, "Exists");
            }
            Expr::ValueQuery(i, _) => {
                out.insert(*i, "Value");
            }
            Expr::TableQuery(i, _) => {
                out.insert(*i, "Table");
            }
            _ => {}
        });
    });
    out.into_iter().collect()
}

/// Gives the composite query that `n` ends in the names of the variables of its
/// operands.
fn name_operands(n: &mut Node, operands: &[SlotNames]) {
    match &mut n.op {
        Op::Combine { names, .. } => *names = operands.to_vec(),
        // The rows of a `UNION DISTINCT`.
        _ => n
            .children
            .iter_mut()
            .for_each(|c| name_operands(c, operands)),
    }
}

/// Sets in `names` those of the variables of input `i` of `n`, when it is an
/// operand of a composite query. No operator above the operand, or beside it,
/// names a slot of it.
fn rename(n: &Node, i: usize, names: &mut [Box<str>]) {
    if let Op::Combine { names: own, .. } = &n.op
        && let Some((first, own)) = own.get(i)
        && let Some(names) = names.get_mut(*first..*first + own.len())
    {
        names.clone_from_slice(own);
    }
}

fn name_of(names: &[Box<str>], s: Slot) -> String {
    names
        .get(s)
        .map_or_else(|| format!("${s}"), |n| n.to_string())
}

/// The name of an operator of a composite query (TS-20 "Operator names").
fn combination_name(op: Combination) -> &'static str {
    match op {
        Combination::Union(_) => "Union",
        Combination::Otherwise => "Otherwise",
        Combination::Except(false) => "Except",
        Combination::Except(true) => "ExceptAll",
        Combination::Intersect(false) => "Intersect",
        Combination::Intersect(true) => "IntersectAll",
    }
}

/// The operator name of `op` (TS-20 "Operator names").
pub(crate) fn op_name(n: &Node) -> &'static str {
    match &n.op {
        Op::Argument => "Argument",
        Op::AllNodesScan { .. } => "AllNodesScan",
        Op::LabelScan { .. } => "NodeByLabelScan",
        Op::IndexSeek {
            seek: Seek::Range(..),
            ..
        } => "NodeIndexSeekByRange",
        Op::IndexSeek { .. } => "NodeIndexSeek",
        Op::Expand { into: false, .. } => "Expand(All)",
        Op::Expand { into: true, .. } => "Expand(Into)",
        // Neo4j's names: `ShortestPath` (its operator of `shortestPath`
        // and `allShortestPaths`) and `Repeat(Trail)` (its operator of a
        // quantified path pattern under DIFFERENT RELATIONSHIPS; Cypher
        // Manual, "Operators"). The selection has no Neo4j operator.
        Op::Repeat(r) if r.shortest.is_some() => "ShortestPath",
        Op::Repeat(_) => "Repeat(Trail)",
        Op::Select { .. } => "PathSelection",
        Op::Product(p) if p.again => "PathCheck",
        Op::Product(_) => "PathMatch",
        Op::Filter(_) => "Filter",
        Op::Apply {
            optional: false, ..
        } => "Apply",
        Op::Apply { optional: true, .. } => "Optional",
        Op::Project(_) => "Projection",
        Op::Aggregate { .. } => "EagerAggregation",
        Op::Distinct(_) => "Distinct",
        Op::Sort(_) => "Sort",
        Op::Top { .. } => "Top",
        Op::Unwind { .. } => "Unwind",
        Op::Eager => "Eager",
        Op::Define(_) => "Define",
        Op::Table(_) => "Table",
        Op::Combine { op, .. } => combination_name(*op),
        Op::Limit { limit: None, .. } => "Skip",
        Op::Limit {
            exhaustive: true, ..
        } => "ExhaustiveLimit",
        Op::Limit { .. } => "Limit",
        Op::Insert { .. } => "Create",
        Op::Set { items, .. } => {
            if items.iter().any(|i| matches!(i, SetItem::All(..))) {
                "SetProperties"
            } else if items.iter().all(|i| matches!(i, SetItem::Label(..))) {
                "SetLabels"
            } else {
                "SetProperty"
            }
        }
        Op::Remove { items, .. } => {
            if items.iter().all(|i| matches!(i, RemoveItem::Label(..))) {
                "RemoveLabels"
            } else {
                "RemoveProperty"
            }
        }
        Op::Delete { detach: true, .. } => "DetachDelete",
        Op::Delete { .. } => "Delete",
        Op::Catalog(_) => "CatalogStatements",
        Op::ProcedureCall { .. } => "ProcedureCall",
        Op::Produce(cols) if cols.is_empty() => "EmptyResult",
        Op::Produce(_) => "ProduceResults",
    }
}

/// `OFFSET o LIMIT l` as written, a parameter by its index.
fn page_details(offset: Option<&Expr>, limit: Option<&Expr>) -> String {
    let show = |e: &Expr| match e {
        Expr::Lit(Value::Int(n)) => n.to_string(),
        Expr::Param(i) => format!("${i}"),
        e => format!("{e:?}"),
    };
    let mut out = Vec::new();
    if let Some(o) = offset {
        out.push(format!("OFFSET {}", show(o)));
    }
    if let Some(l) = limit {
        out.push(format!("LIMIT {}", show(l)));
    }
    out.join(" ")
}

/// The description of `n`'s own operator, without its inputs.
fn describe(n: &Node, names: &[Box<str>]) -> Description {
    let slot = |s: &Slot| name_of(names, *s);
    let (details, identifiers): (String, Vec<String>) = match &n.op {
        Op::AllNodesScan { slot: s, .. } => (slot(s), vec![slot(s)]),
        Op::LabelScan { slot: s, label, .. } => {
            (format!("{}:label#{label}", slot(s)), vec![slot(s)])
        }
        Op::IndexSeek {
            slot: s,
            index,
            label,
            props,
            seek,
            ..
        } => (
            format!(
                "index #{index} on :label#{label}({}) {}",
                props
                    .iter()
                    .map(|p| format!("key#{p}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                match seek {
                    Seek::Eq(_) => "equality",
                    Seek::Range(..) => "range",
                    Seek::Point(_) => "point equality",
                }
            ),
            vec![slot(s)],
        ),
        Op::Expand {
            from,
            edge,
            to,
            dirs,
            ty,
            ..
        } => (
            format!(
                "({})-[{}{}]-{}({})",
                slot(from),
                slot(edge),
                ty.map_or(String::new(), |t| format!(":type#{t}")),
                match *dirs {
                    Dirs::RIGHT => ">",
                    Dirs::LEFT => "<",
                    Dirs::UNDIRECTED => "~",
                    _ => "",
                },
                slot(to)
            ),
            vec![slot(from), slot(edge), slot(to)],
        ),
        Op::Repeat(r) => (
            format!(
                "({})-[{}*{}..{}]-{}({}){}",
                slot(&r.from),
                slot(&r.walk),
                r.min,
                r.max.map_or(String::new(), |m| m.to_string()),
                if r.forward { ">" } else { "<" },
                slot(&r.to),
                match r.shortest {
                    Some(true) => " all shortest",
                    Some(false) => " any shortest",
                    None => "",
                }
            ),
            vec![slot(&r.from), slot(&r.walk), slot(&r.to)],
        ),
        Op::Product(p) => (
            format!(
                "({})-[{}]-{}({}) {:?}{}, {} instructions",
                slot(&p.from),
                slot(&p.path),
                if p.forward { ">" } else { "<" },
                slot(&p.to),
                p.selector,
                p.modes
                    .iter()
                    .map(|m| format!(" {m:?}"))
                    .collect::<String>(),
                p.code.len()
            ),
            vec![slot(&p.from), slot(&p.path), slot(&p.to)],
        ),
        Op::Select {
            selector,
            ends: (a, z),
            path,
        } => (
            format!("{selector:?} per ({}, {})", slot(a), slot(z)),
            vec![slot(a), slot(z), slot(path)],
        ),
        Op::Filter(es) => {
            let mut read: Vec<Slot> = Vec::new();
            for s in es.iter().flat_map(Expr::slots) {
                if !read.contains(&s) {
                    read.push(s);
                }
            }
            let shown: Vec<String> = es.iter().map(|e| format!("{e:?}")).collect();
            (shown.join(" AND "), read.iter().map(slot).collect())
        }
        Op::Project(items) => (String::new(), items.iter().map(|(s, _)| slot(s)).collect()),
        Op::Aggregate { keys, aggs, .. } => (
            format!(
                "keys: {}; aggregates: {}",
                keys.iter()
                    .map(|(s, _)| slot(s))
                    .collect::<Vec<_>>()
                    .join(", "),
                aggs.iter()
                    .map(|(_, k, d, _)| format!("{k:?}{}", if *d { " DISTINCT" } else { "" }))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            keys.iter().map(|(s, _)| slot(s)).collect(),
        ),
        Op::Distinct(ss) => (String::new(), ss.iter().map(slot).collect()),
        Op::Sort(keys) => (
            keys.iter()
                .map(|(e, d)| format!("{e:?} {}", if *d { "DESC" } else { "ASC" }))
                .collect::<Vec<_>>()
                .join(", "),
            Vec::new(),
        ),
        Op::Top {
            keys,
            offset,
            limit,
            ..
        } => (
            format!(
                "{}; {}",
                keys.iter()
                    .map(|(e, d)| format!("{e:?} {}", if *d { "DESC" } else { "ASC" }))
                    .collect::<Vec<_>>()
                    .join(", "),
                page_details(offset.as_ref(), Some(limit))
            ),
            Vec::new(),
        ),
        Op::Limit { offset, limit, .. } => {
            (page_details(offset.as_ref(), limit.as_ref()), Vec::new())
        }
        Op::Unwind {
            slot: s,
            source,
            position,
        } => (
            format!("{source:?} AS {}", slot(s)),
            std::iter::once(s)
                .chain(position.iter().map(|(p, _)| p))
                .map(slot)
                .collect(),
        ),
        Op::Combine { columns, .. } => (String::new(), columns.iter().map(slot).collect()),
        Op::Insert { pattern, .. } => (
            format!(
                "{} nodes, {} edges",
                pattern.nodes.iter().filter(|n| !n.existing).count(),
                pattern.edges.len()
            ),
            pattern.nodes.iter().map(|n| slot(&n.slot)).collect(),
        ),
        Op::Produce(cols) => (
            String::new(),
            cols.iter().map(|(n, _)| n.to_string()).collect(),
        ),
        Op::Catalog(ops) => (format!("{} statements", ops.len()), Vec::new()),
        Op::ProcedureCall {
            routine, yields, ..
        } => (
            format!("{routine:?}"),
            yields.iter().map(|(_, s)| slot(s)).collect(),
        ),
        _ => (String::new(), Vec::new()),
    };
    Description {
        name: op_name(n).to_string(),
        details,
        identifiers,
        estimated_rows: n.est,
        profile: None,
        children: Vec::new(),
    }
}

//! Planning of quantified steps, selective path patterns and path values
//! (rmp #199–#201; [TS-20] Planner).
//!
//! * **Quantified step** ([`Op::Repeat`]): an edge of the join graph
//!   between its end nodes, expanded from either end. Its operator has
//!   three inputs: the rows it extends, and the plans of one iteration of
//!   its body from the entry node (`fwd`) and from the exit node (`bwd`),
//!   each planned as an ordinary pattern with that node bound. The
//!   operator runs one of them per node it extends, with that node in the
//!   argument row, as the right side of an `Apply` runs (Kuzu's recursive
//!   join plans one iteration as a subplan the same way, R-KUZU @
//!   `89f0263` `src/planner/plan/plan_recursive_join.cpp`, studied).
//! * **Selective path pattern** (rmp #200): planned after the rest of the
//!   pattern. When it is one quantified step with a one-edge body between
//!   its end nodes, at most one fewest iteration, and a selector a
//!   breadth-first search answers (`ANY SHORTEST`, `ALL SHORTEST`, `ANY`,
//!   `SHORTEST 1`, `SHORTEST 1 GROUPS`), the step searches instead of
//!   enumerating ([`Repeat::shortest`]). Both end nodes are bound first
//!   (a bidirectional search per pair) when each unbound one has an
//!   equality on a property or an estimate of at most one row; otherwise
//!   the search runs from one end to every node. Any other selective path
//!   pattern is matched as a pattern (every trail), sorted by end nodes and
//!   length, and selected by [`Op::Select`], under an `Apply` per input
//!   row.
//! * **Paths**: a path variable is a `Projection` of the internal path
//!   function over its parts, once they are bound.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use std::collections::BTreeSet;

use super::{Node, OTHER_SELECTIVITY, Op, Planner, Preds, ProductOp, filter, leaf, over, prop_cmp};
use crate::error::Error;
use crate::query::bound::{Dirs, Pattern, Repeat, SearchPattern, Selector};
use crate::query::expr::{CmpOp, Expr, Slot};
use crate::query::functions::Func;
use crate::storage::graph::{OUT, UND};
use crate::types::Value;

/// A quantified step's operator (rmp #199): from the node in slot `from`
/// to the node in slot `to` (checked when `into`), forward when `from` is
/// the step's source node in the pattern. It writes the walk, the end node
/// and the group lists.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RepeatOp {
    pub(crate) graph: usize,
    pub(crate) from: Slot,
    pub(crate) to: Slot,
    pub(crate) into: bool,
    pub(crate) forward: bool,
    /// The slot of the walk, a path value in pattern order.
    pub(crate) walk: Slot,
    pub(crate) min: u64,
    pub(crate) max: Option<u64>,
    pub(crate) entry: Slot,
    pub(crate) exit: Slot,
    /// The body's elements in path order.
    pub(crate) body_walk: Vec<Slot>,
    pub(crate) groups: Vec<(Slot, Slot)>,
    /// `Some(all)`: a shortest-path search ([`Repeat::shortest`]).
    pub(crate) shortest: Option<bool>,
    /// The edges and walks bound before, whose edges the walk may not take
    /// (ID086): an iteration over one is not followed, so that the walks that
    /// repeat it later are not enumerated.
    pub(crate) apart: Vec<Slot>,
}

impl Planner<'_> {
    /// `p(e)` of a quantified step: the rows it gives per start node over
    /// the nodes of the graph, at most 1. Rows per start node: the sum,
    /// over at most three iteration counts from its fewest, of the average
    /// degree of one iteration to that power; the average degree of an
    /// iteration is the product over its edges of their type's edges per
    /// node (twice that for either direction). A heuristic: the statistics
    /// hold no path counts.
    pub(super) fn rep_probability(&self, g: usize, rep: &Repeat) -> f64 {
        let n = self.est.all_nodes(g);
        let degree: f64 = rep
            .body
            .edges
            .iter()
            .map(|e| match e.ty {
                Some(None) => 0.0,
                ty => self.degree(g, ty.flatten(), e.dirs),
            })
            .product();
        let hi = rep.max.unwrap_or(rep.min + 2).min(rep.min + 2);
        let rows: f64 = (rep.min..=hi)
            .map(|k| degree.powi(i32::try_from(k).unwrap_or(i32::MAX)))
            .sum();
        if rep.shortest.is_some() {
            return (rows.min(n) / n).clamp(0.0, 1.0);
        }
        (rows / n).clamp(0.0, 1.0)
    }

    /// The average number of edges of type `ty` a node has in the
    /// directions `dirs`.
    pub(super) fn degree(&self, g: usize, ty: Option<u64>, dirs: Dirs) -> f64 {
        let mut count = 0.0;
        if dirs.directed() > 0 {
            count += self.est.edges(g, None, ty, OUT) * f64::from(dirs.directed());
        }
        if dirs.has(UND) {
            count += self.est.edges(g, None, ty, UND);
        }
        count / self.est.all_nodes(g)
    }

    /// The operator of quantified step `rep` (edge slot `walk`) over
    /// `cur`, from `from_slot` to `to_slot`; `outer`: the slots bound
    /// before the pattern, which its body may read.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn repeat_node(
        &self,
        cur: Node,
        g: usize,
        rep: &Repeat,
        walk: Slot,
        (from_slot, to_slot): (Slot, Slot),
        into: bool,
        forward: bool,
        outer: &BTreeSet<Slot>,
        est: f64,
        apart: Vec<Slot>,
    ) -> Result<Node, Error> {
        let mut fb = outer.clone();
        fb.insert(rep.entry);
        let fwd = self.pattern(leaf(Op::Argument, 1.0), g, &rep.body, &mut fb)?;
        let mut bb = outer.clone();
        bb.insert(rep.exit);
        let bwd = self.pattern(leaf(Op::Argument, 1.0), g, &rep.body, &mut bb)?;
        let op = Op::Repeat(Box::new(RepeatOp {
            graph: g,
            from: from_slot,
            to: to_slot,
            into,
            forward,
            walk,
            min: rep.min,
            max: rep.max,
            entry: rep.entry,
            exit: rep.exit,
            body_walk: rep.walk.clone(),
            groups: rep.groups.clone(),
            shortest: rep.shortest,
            apart,
        }));
        Node::new(op, vec![cur, fwd, bwd], est).bounded()
    }

    /// The projection of the path values `paths` over `cur`, binding
    /// their slots in `preds` when given.
    pub(super) fn path_values(
        cur: Node,
        paths: &[(Slot, Vec<Slot>)],
        bound: &mut BTreeSet<Slot>,
        mut preds: Option<&mut Preds>,
    ) -> Node {
        if paths.is_empty() {
            return cur;
        }
        let items: Vec<(Slot, Expr)> = paths
            .iter()
            .map(|(s, parts)| {
                (
                    *s,
                    Expr::Call(
                        Func::PathJoin,
                        parts.iter().map(|p| Expr::Slot(*p)).collect(),
                    ),
                )
            })
            .collect();
        for (s, _) in paths {
            if bound.insert(*s)
                && let Some(p) = preds.as_deref_mut()
            {
                p.bind(*s);
            }
        }
        let est = cur.est;
        over(Op::Project(items), cur, est)
    }

    /// Whether a selective path pattern is answered by a breadth-first
    /// search (module documentation), and whether it keeps every shortest
    /// path.
    fn bfs_shape(sp: &SearchPattern) -> Option<bool> {
        if !sp.plain {
            return None;
        }
        let p = &sp.pattern;
        let [e] = p.edges.as_slice() else {
            return None;
        };
        let rep = e.rep.as_ref()?;
        if rep.min > 1 || rep.body.edges.len() != 1 || p.nodes.len() > 2 {
            return None;
        }
        let one = |x: &Expr| matches!(x, Expr::Lit(Value::Int(1)));
        match &sp.selector {
            Selector::AnyShortest => Some(false),
            Selector::AllShortest => Some(true),
            Selector::Any(k) | Selector::Shortest(k) if one(k) => Some(false),
            Selector::ShortestGroups(k) if one(k) => Some(true),
            _ => None,
        }
    }

    /// Whether the unbound end node `slot` of a selective path pattern is
    /// worth binding before a search (module documentation): an equality
    /// on one of its properties with a value that reads only `bound` slots,
    /// or an estimate of at most one row.
    pub(super) fn pinned(
        &self,
        g: usize,
        slot: Slot,
        preds: &[Expr],
        bound: &BTreeSet<Slot>,
    ) -> bool {
        preds.iter().any(
            |p| matches!(prop_cmp(p, slot), Some((_, CmpOp::Eq, e)) if Self::independent(e, bound)),
        ) || self.node_estimate(g, slot, preds, bound) <= 1.0
    }

    /// Plans the selective path patterns of a pattern over `cur`, in
    /// order (module documentation).
    pub(super) fn searches(
        &self,
        mut cur: Node,
        g: usize,
        p: &Pattern,
        bound: &mut BTreeSet<Slot>,
    ) -> Result<Node, Error> {
        // The checks that wait for a path pattern after theirs.
        let mut waiting: Vec<(&[Slot], ProductOp)> = Vec::new();
        for (i, sp) in p.searches.iter().enumerate() {
            cur = match (&sp.product, Self::bfs_shape(sp)) {
                (Some(p), _) => {
                    let (cur, check) = self.product(cur, g, sp, p, bound)?;
                    let reads = p.later.as_ref().map_or(&[][..], |l| l.reads.as_slice());
                    waiting.extend(check.map(|c| (reads, c)));
                    cur
                }
                (None, Some(all)) => self.search_bfs(cur, g, sp, all, bound)?,
                (None, None) => self.search_select(cur, g, sp, bound)?,
            };
            let last = i + 1 == p.searches.len();
            let (now, rest): (Vec<_>, Vec<_>) = waiting
                .into_iter()
                .partition(|(reads, _)| last || reads.iter().all(|s| bound.contains(s)));
            waiting = rest;
            for (_, check) in now {
                let est = cur.est * OTHER_SELECTIVITY;
                cur = Node::new(Op::Product(Box::new(check)), vec![cur], est).bounded()?;
            }
        }
        Ok(cur)
    }

    /// A selective path pattern answered by a search.
    fn search_bfs(
        &self,
        cur: Node,
        g: usize,
        sp: &SearchPattern,
        all: bool,
        bound: &mut BTreeSet<Slot>,
    ) -> Result<Node, Error> {
        let mut pat = sp.pattern.clone();
        if let Some(rep) = pat.edges[0].rep.as_mut() {
            rep.shortest = Some(all);
        }
        let (a, z) = sp.ends;
        let pair = [a, z]
            .iter()
            .all(|s| bound.contains(s) || self.pinned(g, *s, &pat.predicates, bound));
        if !pair || a == z {
            // One end, then a search to every node (or the step's
            // `Expand(Into)` form when the other end is bound).
            return self.pattern(cur, g, &pat, bound);
        }
        // Both ends first, then the search between them.
        let outer = bound.clone();
        let (ends_preds, later): (Vec<Expr>, Vec<Expr>) =
            pat.predicates.iter().cloned().partition(|e| {
                e.slots()
                    .iter()
                    .all(|s| *s == a || *s == z || outer.contains(s))
            });
        let ends = Pattern {
            nodes: pat.nodes.clone(),
            edges: Vec::new(),
            predicates: ends_preds,
            paths: Vec::new(),
            searches: Vec::new(),
            post: Vec::new(),
        };
        let mut cur = self.pattern(cur, g, &ends, bound)?;
        let e = &pat.edges[0];
        let rep = e.rep.as_ref().expect("a quantified step");
        let (src, dst) = (pat.nodes[e.src].slot, pat.nodes[e.dst].slot);
        let est = cur.est * self.rep_probability(g, rep).max(f64::MIN_POSITIVE);
        let apart = Vec::new();
        cur = self.repeat_node(
            cur,
            g,
            rep,
            e.slot,
            (src, dst),
            true,
            true,
            &outer,
            est,
            apart,
        )?;
        bound.insert(e.slot);
        bound.extend(rep.groups.iter().map(|(_, s)| *s));
        cur = Self::path_values(cur, &pat.paths, bound, None);
        // Each at the selectivity of any predicate but an equality.
        let est = later.iter().fold(cur.est, |est, _| est * OTHER_SELECTIVITY);
        cur = filter(cur, later);
        cur.est = est;
        cur.bounded()
    }

    /// A selective path pattern matched as a pattern, then selected.
    fn search_select(
        &self,
        cur: Node,
        g: usize,
        sp: &SearchPattern,
        bound: &mut BTreeSet<Slot>,
    ) -> Result<Node, Error> {
        let mut inner = bound.clone();
        let right = self.pattern(leaf(Op::Argument, 1.0), g, &sp.pattern, &mut inner)?;
        let (a, z) = sp.ends;
        let keys = vec![
            (Expr::Slot(a), false),
            (Expr::Slot(z), false),
            (
                Expr::Call(Func::PathLength, vec![Expr::Slot(sp.path)]),
                false,
            ),
        ];
        let est = right.est;
        let sorted = over(Op::Sort(keys), right, est);
        let selected = over(
            Op::Select {
                selector: sp.selector.clone(),
                ends: sp.ends,
                path: sp.path,
            },
            sorted,
            est * OTHER_SELECTIVITY,
        );
        *bound = inner;
        let est = cur.est * selected.est.max(1.0);
        let op = Op::Apply {
            optional: false,
            nulls: Vec::new(),
        };
        Node::new(op, vec![cur, selected], est).bounded()
    }
}

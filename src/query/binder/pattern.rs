//! Binding of graph patterns and insert patterns (rmp #43, #199–#201;
//! [GPML] §4–§6, M-QE §Q2).
//!
//! * **Degrees** ([GPML] §4.4, §4.6): a variable declared in only some
//!   operands of a path pattern union or multiset alternation, or under
//!   `?`, is a conditional singleton; one under a quantifier is a group
//!   variable. The analysis runs over the whole pattern before the feature
//!   gates, so its rule is checked even where the constructs that produce
//!   conditional singletons are gated.
//! * **Join rule**: "implicit equi-joins on conditional singletons are
//!   disallowed" ([GPML] §4.6), and on group variables: a conditional
//!   singleton or a group variable that another path pattern of the graph
//!   pattern, or an earlier statement, also binds fails with 42000; so
//!   does a variable declared both inside and outside a quantifier.
//! * **Normalisation** (§6.2): simplified path patterns are written out
//!   ([`super::simplified`]), and each path pattern that is a list
//!   ([`super::automaton::listed`]) is flattened into node parts, edge
//!   patterns and quantified path primaries. A parenthesized path pattern
//!   (G038) is inlined, its boundary node patterns joined to the node
//!   patterns around it, as are adjacent node patterns (G046): one node with
//!   several names becomes one slot, or an equality when both names were
//!   bound before. A path pattern that starts or ends with an edge or a
//!   quantified primary gets an anonymous node there, as does an edge or a
//!   quantified primary directly followed by another (G047). An edge
//!   pointing left (G043) is bound pointing right from the next node; the
//!   others keep their directions ([`PEdge::dirs`]).
//! * **Quantified path primaries** (G035, G036; rmp #199) become a
//!   [`Repeat`] step between the node before and the node after them: one
//!   iteration is a pattern of its own, with its own slots, from its first
//!   node to its last; each variable it declares is a group variable, a
//!   list slot of the same name outside it. A quantified edge is the
//!   iteration `() edge ()`.
//! * **Other path patterns** (unions, `?`, nested quantifiers, subpath
//!   variables and modes, iterations that read outside them, lists whose
//!   equal matches must be merged, and walks or restrictive modes that a
//!   quantified step does not follow; rmp #570–#574)
//!   go to the path matcher ([`super::automaton`]), as a [`SearchPattern`]
//!   each.
//! * **Match and path modes** (G002, G003, G010–G013; rmp #573): DIFFERENT
//!   EDGES is the default; a restrictive mode over a list without a
//!   quantified step is a `<>` predicate per pair of its elements.
//! * **Path variables** (G004; rmp #201) are value slots computed from the
//!   path pattern's parts in path order ([`Pattern::paths`]).
//! * **Selective path patterns** (G005, G016–G020; rmp #200) bind to a
//!   [`SearchPattern`] each, with their own elements; `ALL` (G015) keeps
//!   every path and binds as a plain path pattern.
//! * **Edge uniqueness** (ID086, DIFFERENT EDGES): two edge variables of
//!   one graph pattern never bind the same edge, by a `<>` predicate per
//!   pair, or an edges-disjoint check when one is the walk of a
//!   quantified step (whose own edges the executor keeps distinct).
//! * Element predicates become conjuncts: label tests, property
//!   specifications (`=`), the `WHERE` clauses of elements and of
//!   parentheses (G050), which may read other elements of the graph pattern
//!   (G041, G051), and the graph pattern's `WHERE`.

use std::collections::{BTreeMap, BTreeSet};

use super::Binder;
use super::automaton::{Conditions, Draft, Source, end_node, split};
use super::statements::rule;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::bound::{
    Check, Degree, Dirs, IEdge, INode, InsertPattern, Later, Name, PEdge, PNode, Part, PathExpr,
    Pattern, Product, Project, Repeat, SearchPattern, Selector, Ty, VarKind,
};
use crate::query::expr::graph::GraphOp;
use crate::query::expr::{CmpOp, Expr, LabelTest, Slot};
use crate::query::features::gate;
use crate::query::functions::Func;
use crate::query::span::{Span, Spanned};
use crate::types::Value;

/// A variable's declarations in one path pattern: its kind and degree.
pub(super) type Decls = BTreeMap<Box<str>, (VarKind, Degree)>;

/// Degree analysis of one path pattern expression (module documentation).
pub(super) fn degrees(e: &ast::PathPatternExpr, cond: bool, group: bool, out: &mut Decls) {
    let degree = if group {
        Degree::Group
    } else if cond {
        Degree::Conditional
    } else {
        Degree::Singleton
    };
    match e {
        ast::PathPatternExpr::Union(xs) | ast::PathPatternExpr::Alternation(xs) => {
            let branches: Vec<Decls> = xs
                .iter()
                .map(|Spanned(x, _)| {
                    let mut d = Decls::new();
                    degrees(x, cond, group, &mut d);
                    d
                })
                .collect();
            for b in &branches {
                for (name, (kind, d)) in b {
                    let everywhere = branches.iter().all(|o| o.contains_key(name));
                    let d = if everywhere {
                        *d
                    } else {
                        Degree::Conditional.max_of(*d)
                    };
                    merge(out, name, *kind, d);
                }
            }
        }
        ast::PathPatternExpr::Concat(xs) => {
            for Spanned(x, _) in xs {
                degrees(x, cond, group, out);
            }
        }
        ast::PathPatternExpr::Quantified { path, .. } => degrees(&path.0, cond, true, out),
        ast::PathPatternExpr::Questioned(x) => degrees(&x.0, true, group, out),
        ast::PathPatternExpr::Grouped(g) => {
            degrees(&g.expr.0, cond, group, out);
            if let Some(Spanned(v, _)) = &g.variable {
                merge(out, v, VarKind::Value, degree);
            }
        }
        ast::PathPatternExpr::Element(el) => {
            let (filler, kind) = match el {
                ast::ElementPattern::Node(f) => (f, VarKind::Node),
                ast::ElementPattern::Edge { filler, .. } => (filler, VarKind::Edge),
            };
            if let Some(Spanned(v, _)) = &filler.variable {
                merge(out, v, kind, degree);
            }
        }
        ast::PathPatternExpr::Simplified(_) => {}
    }
}

impl Degree {
    /// The weaker of two degrees: group over conditional over singleton.
    fn max_of(self, other: Degree) -> Degree {
        match (self, other) {
            (Degree::Group, _) | (_, Degree::Group) => Degree::Group,
            (Degree::Conditional, _) | (_, Degree::Conditional) => Degree::Conditional,
            _ => Degree::Singleton,
        }
    }
}

fn merge(out: &mut Decls, name: &str, kind: VarKind, d: Degree) {
    out.entry(name.into())
        .and_modify(|(_, old)| *old = old.max_of(d))
        .or_insert((kind, d));
}

/// The directions of an edge pattern, abbreviated or full (`-[]->`, whose
/// abbreviated form is `->`), with the gates of its form.
pub(super) fn direction(d: ast::EdgeDirection, abbreviated: bool) -> Result<Dirs, Error> {
    use ast::EdgeDirection as D;
    let undirected = matches!(
        d,
        D::Undirected | D::LeftOrUndirected | D::UndirectedOrRight
    );
    if abbreviated {
        gate(match d {
            D::Right | D::Left | D::AnyDirection => "G044",
            _ => "G045",
        })?;
    }
    if undirected {
        gate("GH02")?;
    } else if d != D::Right {
        gate("G043")?;
    }
    Ok(match d {
        D::Right => Dirs::RIGHT,
        D::Left => Dirs::LEFT,
        D::LeftOrRight => Dirs::LEFT_OR_RIGHT,
        D::AnyDirection => Dirs::ANY,
        D::Undirected => Dirs::UNDIRECTED,
        D::LeftOrUndirected => Dirs::LEFT_OR_UNDIRECTED,
        D::UndirectedOrRight => Dirs::UNDIRECTED_OR_RIGHT,
    })
}

/// The body of a quantified path primary: an edge pattern (G036) or a
/// parenthesized path pattern (G035).
#[derive(Debug, Clone, Copy)]
enum Body<'a> {
    Edge(&'a ast::ElementPatternFiller, Dirs),
    /// With the `WHERE` clause of the parentheses (G050).
    Path(&'a ast::PathPatternExpr, Option<&'a Spanned<ast::Expr>>),
}

/// One part of a flattened path pattern (module documentation).
#[derive(Debug)]
enum Item<'a> {
    /// A node pattern, or the node patterns that a parenthesized path
    /// pattern's boundary joins; `open`: it ended a parenthesized path
    /// pattern, so the next node pattern joins it too.
    Node {
        fillers: Vec<&'a ast::ElementPatternFiller>,
        open: bool,
    },
    /// An edge pattern.
    Edge(&'a ast::ElementPatternFiller, Dirs),
    /// A quantified path primary.
    Rep {
        body: Body<'a>,
        min: u64,
        max: Option<u64>,
    },
}

/// The feature code of a path mode.
pub(super) fn mode_code(m: ast::PathMode) -> &'static str {
    match m {
        ast::PathMode::Walk => "G010",
        ast::PathMode::Trail => "G011",
        ast::PathMode::Simple => "G012",
        ast::PathMode::Acyclic => "G013",
    }
}

/// The value of a quantifier bound, with the literal forms' gates as in
/// an expression (GL01–GL03).
///
/// # Errors
///
/// 22003 above the `INT64` maximum (IL018, as Neo4j's `Long.MaxValue`).
fn bound_value(i: &ast::UnsignedInteger) -> Result<u64, Error> {
    Ok(super::expr::unsigned_count(i)?.unsigned_abs())
}

/// The fewest and most iterations of a quantifier (G060: bounded, G061:
/// unbounded). As Neo4j, an upper bound of 0 and a lower bound above the
/// upper one fail when the statement is compiled
/// (`SemanticPatternCheck.checkQuantifier`, studied only): 42000.
pub(super) fn bounds(q: &ast::PatternQuantifier) -> Result<(u64, Option<u64>), Error> {
    match q {
        ast::PatternQuantifier::Asterisk => {
            gate("G061")?;
            Ok((0, None))
        }
        ast::PatternQuantifier::Plus => {
            gate("G061")?;
            Ok((1, None))
        }
        ast::PatternQuantifier::Fixed(Spanned(n, _)) => {
            gate("G060")?;
            let n = bound_value(n)?;
            if n == 0 {
                return Err(rule("a quantifier with an upper bound of 0"));
            }
            Ok((n, Some(n)))
        }
        ast::PatternQuantifier::General {
            lower_bound,
            upper_bound,
        } => {
            let lo = match lower_bound {
                Some(Spanned(i, _)) => bound_value(i)?,
                None => 0,
            };
            match upper_bound {
                None => {
                    gate("G061")?;
                    Ok((lo, None))
                }
                Some(Spanned(i, _)) => {
                    gate("G060")?;
                    let hi = bound_value(i)?;
                    if hi == 0 {
                        return Err(rule("a quantifier with an upper bound of 0"));
                    }
                    if lo > hi {
                        return Err(rule(&format!(
                            "a quantifier whose lower bound {lo} exceeds its upper bound {hi}"
                        )));
                    }
                    Ok((lo, Some(hi)))
                }
            }
        }
    }
}

/// Appends a node pattern: it joins the node pattern before it, which
/// describes the same node (G046 unless that one ended a parenthesized path
/// pattern).
fn push_node<'a>(out: &mut Vec<Item<'a>>, f: &'a ast::ElementPatternFiller) -> Result<(), Error> {
    if let Some(Item::Node { fillers, open }) = out.last_mut() {
        if !*open {
            gate("G046")?;
        }
        fillers.push(f);
        *open = false;
        return Ok(());
    }
    out.push(Item::Node {
        fillers: vec![f],
        open: false,
    });
    Ok(())
}

/// Flattens a path pattern expression that is a list
/// ([`super::automaton::listed`]) into its parts (module documentation) and
/// the `WHERE` clauses of its parenthesized path patterns, with the gates of
/// its constructs. `quantified`: inside a quantified path primary.
fn flatten<'a>(
    e: &'a ast::PathPatternExpr,
    quantified: bool,
    out: &mut Vec<Item<'a>>,
    wheres: &mut Vec<&'a Spanned<ast::Expr>>,
) -> Result<(), Error> {
    let other = || crate::query::expr::internal("a path pattern that is no list");
    match e {
        ast::PathPatternExpr::Union(_)
        | ast::PathPatternExpr::Alternation(_)
        | ast::PathPatternExpr::Questioned(_)
        | ast::PathPatternExpr::Simplified(_) => Err(other()),
        ast::PathPatternExpr::Concat(xs) => {
            for Spanned(x, _) in xs {
                flatten(x, quantified, out, wheres)?;
            }
            Ok(())
        }
        ast::PathPatternExpr::Element(ast::ElementPattern::Node(f)) => push_node(out, f),
        ast::PathPatternExpr::Element(ast::ElementPattern::Edge {
            direction: d,
            filler,
            abbreviated,
        }) => {
            out.push(Item::Edge(filler, direction(*d, *abbreviated)?));
            Ok(())
        }
        ast::PathPatternExpr::Grouped(g) => {
            gate("G038")?;
            if let Some(w) = &g.where_clause {
                gate("G050")?;
                wheres.push(w);
            }
            let mut inner = Vec::new();
            flatten(&g.expr.0, quantified, &mut inner, wheres)?;
            let n = inner.len();
            for (i, item) in inner.into_iter().enumerate() {
                match item {
                    Item::Node { fillers, .. } => {
                        // The boundary node patterns of the parenthesized
                        // path pattern are those of the path around it.
                        let last = i + 1 == n;
                        if i == 0
                            && let Some(Item::Node {
                                fillers: before,
                                open,
                            }) = out.last_mut()
                        {
                            before.extend(fillers);
                            *open = last;
                            continue;
                        }
                        out.push(Item::Node {
                            fillers,
                            open: last,
                        });
                    }
                    other => out.push(other),
                }
            }
            Ok(())
        }
        ast::PathPatternExpr::Quantified { path, quantifier } => {
            if quantified {
                return Err(other());
            }
            let body = match &path.0 {
                ast::PathPatternExpr::Element(ast::ElementPattern::Edge {
                    direction: d,
                    filler,
                    abbreviated,
                }) => {
                    gate("G036")?;
                    Body::Edge(filler, direction(*d, *abbreviated)?)
                }
                ast::PathPatternExpr::Grouped(g) => {
                    gate("G035")?;
                    gate("G038")?;
                    if g.where_clause.is_some() {
                        gate("G050")?;
                    }
                    Body::Path(&g.expr.0, g.where_clause.as_ref())
                }
                _ => {
                    return Err(rule(
                        "a quantified path pattern must contain an edge pattern",
                    ));
                }
            };
            let (min, max) = bounds(&quantifier.0)?;
            out.push(Item::Rep { body, min, max });
            Ok(())
        }
    }
}

/// The variables of a pattern being bound: names and slots, the slots it
/// declared, and, inside a quantified path primary, the names declared
/// outside it, which its variables may not join (group variables, [GPML]
/// §4.6).
pub(super) struct Names {
    pub(super) local: Vec<(Box<str>, Slot)>,
    pub(super) fresh: Vec<Slot>,
    pub(super) outer: Option<Vec<Box<str>>>,
}

/// A connector waiting for the node after it.
enum Conn<'a> {
    Edge(Slot, &'a ast::ElementPatternFiller, Dirs),
    Rep(Box<BodyBuild<'a>>),
}

/// A quantified path primary being bound: its iteration's elements and
/// variables, its bounds, end nodes, path-order slots, group variables and
/// the slot of the walk it matches.
struct BodyBuild<'a> {
    build: Build<'a>,
    names: Vec<(Box<str>, Slot)>,
    min: u64,
    max: Option<u64>,
    entry: Slot,
    exit: Slot,
    walk: Vec<Slot>,
    groups: Vec<(Slot, Slot)>,
    slot: Slot,
}

/// A pattern being bound: its nodes and edges, the element predicates
/// bound once every variable of the graph pattern is declared, its
/// conjuncts, its quantified steps' bodies (by edge index) and its path
/// values.
#[derive(Default)]
struct Build<'a> {
    nodes: Vec<PNode>,
    edges: Vec<PEdge>,
    pending: Vec<(Slot, VarKind, &'a ast::ElementPatternFiller)>,
    /// The `WHERE` clauses of its parenthesized path patterns.
    wheres: Vec<&'a Spanned<ast::Expr>>,
    predicates: Vec<Expr>,
    /// The slots of a path pattern of the path matcher.
    extra: Vec<Slot>,
    bodies: Vec<(usize, BodyBuild<'a>)>,
    paths: Vec<(Slot, Vec<Slot>)>,
}

impl Build<'_> {
    /// The slots the pattern binds: nodes, edges and walks, group
    /// variables and paths.
    fn slots(&self) -> Vec<Slot> {
        let mut v: Vec<Slot> = self.nodes.iter().map(|n| n.slot).collect();
        for e in &self.edges {
            v.push(e.slot);
            if let Some(r) = &e.rep {
                v.extend(r.groups.iter().map(|(_, g)| *g));
            }
        }
        for (_, body) in &self.bodies {
            v.extend(body.groups.iter().map(|(_, g)| *g));
        }
        v.extend(self.paths.iter().map(|(s, _)| *s));
        v.extend(&self.extra);
        v
    }

    /// The bound pattern, without selective path patterns.
    fn into_pattern(self) -> Pattern {
        Pattern {
            nodes: self.nodes,
            edges: self.edges,
            predicates: self.predicates,
            paths: self.paths,
            searches: Vec::new(),
            post: Vec::new(),
        }
    }
}

/// The order in which path patterns matched on their own are matched: each
/// once every slot that its conditions read is bound, by itself or by any
/// path pattern before it. Where that is possible for none, one without a
/// selector comes next, with the slots its conditions still wait for
/// ([`Later`]): preferably one whose length has a bound. A selection has to be
/// made with all its conditions, so it cannot. `start`: the first slot of the
/// graph pattern.
///
/// `None` when only selections that read each other's variables are left, which
/// [`circle`] refuses before.
fn in_order(
    searches: &[Search<'_>],
    main: &BTreeSet<Slot>,
    start: Slot,
) -> Option<Vec<(usize, Vec<Slot>)>> {
    let mut order: Vec<(usize, Vec<Slot>)> = Vec::with_capacity(searches.len());
    let slots: Vec<BTreeSet<Slot>> = searches
        .iter()
        .map(|s| s.build.slots().into_iter().collect())
        .collect();
    // Those that no path pattern in `order` binds yet; a slot of the join plan
    // or of an earlier statement is never one.
    let mut unbound: BTreeSet<Slot> = slots.iter().flatten().copied().collect();
    unbound.retain(|s| *s >= start && !main.contains(s));
    while order.len() < searches.len() {
        let mut rest: Vec<(usize, Vec<Slot>)> = (0..searches.len())
            .filter(|i| !order.iter().any(|(x, _)| x == i))
            .map(|i| {
                let late = |s: &&Slot| unbound.contains(s) && !slots[i].contains(s);
                (i, searches[i].reads.iter().filter(late).copied().collect())
            })
            .collect();
        let ready = rest.iter().position(|(_, late)| late.is_empty());
        let bounded = |s: &Search<'_>| {
            let mut bounded = true;
            if let Some((expr, ..)) = &s.product {
                expr.walk(&mut |e| bounded &= !matches!(e, PathExpr::Quant { max: None, .. }));
            }
            bounded
        };
        let at = ready.or_else(|| {
            (0..rest.len())
                .filter(|at| searches[rest[*at].0].mark.is_some())
                .min_by_key(|at| !bounded(&searches[rest[*at].0]))
        });
        let next = rest.swap_remove(at?);
        unbound.retain(|s| !slots[next.0].contains(s));
        order.push(next);
    }
    Some(order)
}

/// A variable that a selection of `searches` reads although only a selection
/// that waits for it declares it, if there is one: each path pattern is solved
/// on its own ([GPML] §6.5), so these have no order. `known`: the variables of
/// the path patterns without a selection.
///
/// The names count, not the slots, as in [`Binder::isolated`]: that `b` is the
/// node of `a` under `(a) (b)` is known once that path pattern is matched.
fn circle<'a>(searches: &'a [Search<'_>], mut known: BTreeSet<&'a str>) -> Option<&'a str> {
    let mut left: Vec<&'a Search<'_>> = searches
        .iter()
        .filter(|s| s.selector != Selector::All)
        .collect();
    while !left.is_empty() {
        let unknown: Vec<Option<&'a str>> = left
            .iter()
            .map(|s| {
                let mut names = s.names.difference(&s.declares).map(|n| &**n);
                names.find(|n| !known.contains(n))
            })
            .collect();
        let Some(at) = unknown.iter().position(Option::is_none) else {
            return unknown[0];
        };
        known.extend(left.remove(at).declares.iter().map(|n| &**n));
    }
    None
}

/// The edge uniqueness check (ID086) of two edge slots, each an edge or
/// the walk of a quantified step.
fn distinct_edges(a: Slot, a_walk: bool, b: Slot, b_walk: bool) -> Expr {
    if a_walk || b_walk {
        Expr::Call(Func::EdgesDisjoint, vec![Expr::Slot(a), Expr::Slot(b)])
    } else {
        Expr::Cmp(CmpOp::Ne, Box::new(Expr::Slot(a)), Box::new(Expr::Slot(b)))
    }
}

/// 42000 for the edge variable `name` of two edge patterns of one graph
/// pattern. Under DIFFERENT EDGES (ID086) one edge is never matched twice in
/// one graph-pattern match, so such a variable could never bind. Neo4j
/// rejects it when the statement is compiled ("Cannot use the same
/// relationship variable … for multiple relationships"; openCypher TCK
/// `Match3.feature` [29], RelationshipUniquenessViolation). An edge variable
/// of an earlier statement used by one edge pattern stays a join.
pub(super) fn twice(name: &str) -> Error {
    rule(&format!(
        "the edge variable '{name}' is declared by more than one edge pattern of one graph \
         pattern"
    ))
}

/// How a path pattern is matched.
enum Form<'a> {
    /// By the join plan: its parts, and the distinctness that its path mode
    /// adds.
    Listed(Vec<Item<'a>>, Vec<&'a Spanned<ast::Expr>>, Distinct),
    /// By the path matcher ([`super::automaton`]).
    Product,
}

/// The elements of a listed path pattern that must differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Distinct {
    /// None, besides the edges of the graph pattern under DIFFERENT EDGES.
    Nothing,
    /// Its edges: TRAIL under REPEATABLE ELEMENTS.
    Edges,
    /// Its nodes: ACYCLIC, or with `true` SIMPLE, whose first node may be
    /// its last.
    Nodes(bool),
    /// Its end nodes: ACYCLIC over a shortest path with an edge.
    Ends,
}

/// A path pattern and how it is matched.
struct Planned<'a> {
    pattern: &'a ast::PathPattern,
    span: Span,
    expr: &'a ast::PathPatternExpr,
    selector: Option<Selector>,
    mode: Option<ast::PathMode>,
    /// Whether equal matches are merged ([`super::automaton::ambiguous`]).
    merges: bool,
    form: Form<'a>,
}

/// A path pattern matched after the others, being bound.
struct Search<'a> {
    build: Build<'a>,
    selector: Selector,
    ends: (Slot, Slot),
    path: Slot,
    /// The expression, the sources of its conditions and the slots of
    /// unbounded length, for the path matcher.
    product: Option<(PathExpr, Vec<Source<'a>>, BTreeSet<Slot>)>,
    /// Whether equal matches are merged.
    merges: bool,
    /// The path mode of its prefix, and whether a walk may repeat edges.
    mode: Option<ast::PathMode>,
    /// The slots of the graph pattern its conditions read.
    reads: BTreeSet<Slot>,
    /// The variables it declares, and those that its conditions name and that
    /// the graph pattern declares, both only where [`circle`] needs them.
    declares: BTreeSet<Box<str>>,
    names: BTreeSet<Box<str>>,
    /// Conditions of its expression that also find its end nodes.
    found: Vec<Expr>,
    /// The slot of [`Later::mark`], where its conditions may wait: without a
    /// selector, beside another path pattern.
    mark: Option<Slot>,
}

/// Whether a breadth-first search over nodes finds the paths of `items` that
/// `selector` keeps (`plan::path` `bfs_shape`), and with them the shortest
/// ones under every path mode: one quantified edge, at most one fewest
/// iteration, one path or length kept, and no condition of an end node or of
/// the path (`wheres`) that reads the variables between them. The shortest
/// path between two nodes repeats none. One that comes back to its start has
/// at least one edge; it repeats an edge only if it can cross one both ways,
/// which `different` excludes.
fn shortest_step(
    b: &Binder<'_>,
    items: &[Item<'_>],
    wheres: &[&Spanned<ast::Expr>],
    selector: Option<&Selector>,
    different: bool,
) -> Option<u64> {
    let one = |x: &Expr| matches!(x, Expr::Lit(Value::Int(1)));
    match selector? {
        Selector::AnyShortest | Selector::AllShortest => {}
        Selector::Any(k) | Selector::Shortest(k) | Selector::ShortestGroups(k) if one(k) => {}
        _ => return None,
    }
    let mut step = None;
    let mut nodes = Vec::new();
    for i in items {
        match i {
            Item::Node { fillers, .. } => nodes.extend(fillers.iter().copied()),
            Item::Edge(..) => return None,
            Item::Rep { body, min, .. } => {
                if step.replace((body, *min)).is_some() {
                    return None;
                }
            }
        }
    }
    let (body, min) = step?;
    let mut inside = Decls::new();
    let dirs = match body {
        Body::Edge(f, dirs) => {
            if let Some(Spanned(v, _)) = &f.variable {
                merge(&mut inside, v, VarKind::Edge, Degree::Group);
            }
            *dirs
        }
        Body::Path(e, _) => {
            degrees(e, false, true, &mut inside);
            let (mut parts, mut wheres) = (Vec::new(), Vec::new());
            flatten(e, true, &mut parts, &mut wheres).ok()?;
            let mut edges = parts.iter().filter_map(|i| match i {
                Item::Edge(_, d) => Some(*d),
                _ => None,
            });
            let dirs = edges.next()?;
            if edges.next().is_some() {
                return None;
            }
            dirs
        }
    };
    if min > 1 || min == 1 && dirs.both_ways() && !different {
        return None;
    }
    let names: Vec<&str> = inside.keys().map(|n| &**n).collect();
    let reads = nodes.iter().any(|f| {
        let e = ast::PathPatternExpr::Element(ast::ElementPattern::Node((*f).clone()));
        super::automaton::reads(b, &e, &names)
    }) || wheres
        .iter()
        .any(|w| super::automaton::mentions(b.text_of(w.1), &names));
    (!reads).then_some(min)
}

impl Binder<'_> {
    /// Binds the graph pattern of a `MATCH` in graph `graph`; its
    /// variables join the scope.
    pub(super) fn bind_graph_pattern(
        &mut self,
        gp: &ast::GraphPattern,
        graph: usize,
    ) -> Result<Pattern, Error> {
        // Not for the patterns of the subqueries in its conditions.
        let tested = std::mem::take(&mut self.tested);
        // DIFFERENT EDGES is the default (ID086).
        let different = match &gp.match_mode {
            None => true,
            Some(Spanned(m, span)) => {
                let (code, different) = match m {
                    ast::MatchMode::DifferentEdges => ("G002", true),
                    ast::MatchMode::RepeatableElements => ("G003", false),
                };
                self.at(*span, |_| gate(code))?;
                different
            }
        };
        if let Some(Spanned(k, span)) = &gp.keep {
            let code = match k {
                ast::PathPatternPrefix::PathMode(_) => "G006",
                ast::PathPatternPrefix::PathSearch(_) => "G007",
            };
            self.at(*span, |_| gate(code))?;
        }
        let exprs = gp
            .patterns
            .iter()
            .map(|Spanned(p, span)| self.at(*span, |b| b.written_out(&p.expr.0)))
            .collect::<Result<Vec<_>, Error>>()?;
        for name in &gp.temporary {
            if self.taken(name) {
                return Err(rule(&format!(
                    "the TEMP variable '{name}' is already bound"
                )));
            }
        }
        // Degrees, the conditional-singleton join rule, and the same rule
        // for group variables ([GPML] §4.6: implicit equi-joins on group
        // variables are disallowed).
        let per_path: Vec<Decls> = exprs
            .iter()
            .map(|e| {
                let mut d = Decls::new();
                degrees(e, false, false, &mut d);
                d
            })
            .collect();
        for (i, decls) in per_path.iter().enumerate() {
            for (name, (kind, d)) in decls {
                if *d == Degree::Singleton && *kind != VarKind::Value {
                    continue;
                }
                let elsewhere = per_path
                    .iter()
                    .enumerate()
                    .any(|(j, o)| j != i && o.contains_key(name));
                if elsewhere || self.taken(name) {
                    let what = match *d {
                        Degree::Group => "group variable",
                        Degree::Conditional => "conditional singleton",
                        Degree::Singleton => "subpath variable",
                    };
                    return Err(rule(&format!("an implicit join on the {what} '{name}'")));
                }
            }
        }
        let shadows = self.join_values(&per_path, graph);
        // Gates, prefixes and the form of each path pattern.
        let names: Vec<&str> = per_path
            .iter()
            .flat_map(|d| d.keys())
            .chain(
                gp.patterns
                    .iter()
                    .filter_map(|p| p.0.variable.as_ref().map(|v| &v.0)),
            )
            .map(|n| &**n)
            .collect();
        let start_slot = self.next;
        // Only two selections can wait for each other ([`circle`]).
        let chooses = |p: &ast::PathPattern| {
            let prefix = p.prefix.as_ref().or(gp.keep.as_ref()).map(|p| &p.0);
            matches!(prefix, Some(ast::PathPatternPrefix::PathSearch(_)))
        };
        let ordered = gp.patterns.iter().filter(|p| chooses(&p.0)).count() > 1;
        // The variables that a node pattern of another path pattern or an
        // earlier statement also binds.
        let shared: BTreeSet<&str> = if ordered {
            let mut uses: BTreeMap<&str, usize> = BTreeMap::new();
            for name in per_path.iter().flat_map(|d| d.keys()) {
                *uses.entry(name).or_default() += 1;
            }
            uses.into_iter()
                .filter(|(n, k)| *k > 1 || self.taken(n))
                .map(|(n, _)| n)
                .collect()
        } else {
            BTreeSet::new()
        };
        let mut plans = Vec::with_capacity(gp.patterns.len());
        for (p, expr) in gp.patterns.iter().zip(&exprs) {
            plans.push(self.at(p.1, |b| {
                b.planned(
                    p,
                    expr,
                    gp.keep.as_ref(),
                    different,
                    tested,
                    (&names, &shared),
                )
            })?);
        }
        self.isolated(&plans, &per_path)?;
        // Variables: first every element of every path pattern, so that
        // element predicates can name their own element.
        let mut n = Names {
            local: Vec::new(),
            fresh: Vec::new(),
            outer: None,
        };
        let mut main = Build::default();
        let mut searches: Vec<Search<'_>> = Vec::new();
        for (p, decls) in plans.iter().zip(&per_path) {
            let (span, var) = (p.span, &p.pattern.variable);
            let mut own = Build::default();
            let separate = p.selector.is_some() || matches!(p.form, Form::Product);
            let b = if separate { &mut own } else { &mut main };
            let (ends, parts, product) = match &p.form {
                Form::Listed(items, wheres, distinct) => {
                    let (first, last, parts) =
                        self.at(span, |me| me.bind_items(items, graph, &mut n, b))?;
                    b.wheres.extend(wheres);
                    let ends = (b.nodes[first].slot, b.nodes[last].slot);
                    self.at(span, |me| me.distinct(*distinct, &parts, ends, b))?;
                    (ends, parts, None)
                }
                Form::Product => {
                    let mut d = Draft {
                        graph,
                        different,
                        sources: Vec::new(),
                        unbounded: BTreeSet::new(),
                    };
                    let (expr, _) = self.at(span, |me| me.draft(p.expr, &mut d, &mut n))?;
                    let mut end = |first: bool| match end_node(&expr, first) {
                        Some((s, _)) => s,
                        None => {
                            let s = self.hidden(VarKind::Node, Some(graph));
                            n.fresh.push(s);
                            s
                        }
                    };
                    let ends = (end(true), end(false));
                    for s in [ends.0, ends.1] {
                        node_index(&mut b.nodes, s, &n.fresh);
                    }
                    b.extra = expr.slots();
                    (ends, Vec::new(), Some((expr, d.sources, d.unbounded)))
                }
            };
            let path = match var {
                Some(Spanned(name, vspan)) => {
                    if n.local.iter().any(|(x, _)| x == name) || self.taken(name) {
                        return Err(self.locate(
                            rule(&format!("the path variable '{name}' is bound twice")),
                            *vspan,
                        ));
                    }
                    let s = self.slot(name, VarKind::Value, Ty::Any, None);
                    self.plain.insert(s);
                    n.local.push((name.clone(), s));
                    n.fresh.push(s);
                    Some(s)
                }
                None => None,
            };
            if !separate {
                if let Some(s) = path {
                    main.paths.push((s, parts));
                }
                continue;
            }
            let s = path.unwrap_or_else(|| self.hidden(VarKind::Value, None));
            if product.is_none() {
                own.paths.push((s, parts));
            } else {
                own.extra.push(s);
            }
            let selector = p.selector.clone().unwrap_or(Selector::All);
            let waits = selector == Selector::All && product.is_some() && plans.len() > 1;
            let mark = waits.then(|| self.hidden(VarKind::Value, None));
            searches.push(Search {
                build: own,
                selector,
                ends,
                path: s,
                product,
                merges: p.merges,
                mode: p.mode,
                reads: BTreeSet::new(),
                declares: if ordered {
                    let var = var.as_ref().map(|v| v.0.clone());
                    decls.keys().cloned().chain(var).collect()
                } else {
                    BTreeSet::new()
                },
                names: BTreeSet::new(),
                found: Vec::new(),
                mark,
            });
        }
        if different {
            // An edge variable of two edge patterns ([`twice`]); inside one
            // expression the path matcher's draft found it.
            let mut seen: Vec<Slot> = Vec::new();
            for b in std::iter::once(&main).chain(searches.iter().map(|s| &s.build)) {
                let listed = b.edges.iter().map(|e| e.slot);
                let own: Vec<Slot> = listed
                    .chain(
                        b.extra
                            .iter()
                            .copied()
                            .filter(|s| self.slots[*s].kind == VarKind::Edge),
                    )
                    .collect();
                for s in own {
                    if seen.contains(&s) {
                        let span = gp.patterns.first().map_or_else(Span::default, |p| p.1);
                        return Err(self.locate(twice(&self.slots[s].name), span));
                    }
                    seen.push(s);
                }
            }
        }
        for (name, slot) in &n.local {
            self.scope.push((name.clone(), *slot));
        }
        // Element predicates. A condition of the joined path patterns that
        // reads an element of one matched after them waits for it.
        let mut post: Vec<Expr>;
        let main_slots: BTreeSet<Slot> = main.slots().into_iter().collect();
        let after: BTreeSet<Slot> = searches
            .iter()
            .flat_map(|s| s.build.slots())
            .filter(|s| *s >= start_slot && !main_slots.contains(s))
            .collect();
        // The equality of a node with one of them waits too.
        let equal = std::mem::take(&mut main.predicates);
        (post, main.predicates) =
            (equal.into_iter()).partition(|e| e.slots().iter().any(|s| after.contains(s)));
        for c in self.finish_build(&mut main, start_slot)? {
            if c.reads.iter().any(|s| after.contains(s)) {
                post.push(c.expr);
            } else {
                main.predicates.push(c.expr);
            }
        }
        let mut done: Vec<SearchPattern> = Vec::with_capacity(searches.len());
        let mut bound: Vec<Search<'_>> = Vec::with_capacity(searches.len());
        for mut s in searches {
            // The equality of a node with one that another of them binds
            // waits for both.
            let known: BTreeSet<Slot> = s.build.slots().into_iter().collect();
            let here = |x: &Slot| known.contains(x) || !after.contains(x);
            let (now, later): (Vec<Expr>, Vec<Expr>) = std::mem::take(&mut s.build.predicates)
                .into_iter()
                .partition(|e| e.slots().iter().all(here));
            s.build.predicates = now;
            post.extend(later);
            let named = ordered && s.selector != Selector::All;
            if named {
                self.named.push(std::cell::RefCell::default());
            }
            let plain = self.finish_search(&mut s, start_slot, different, &after, &mut post);
            if named && let Some(all) = self.named.pop() {
                let all = all.into_inner().into_iter().filter(|x| n.local.contains(x));
                s.names = all.map(|(name, _)| name).collect();
            }
            let plain = plain?;
            bound.push(s);
            done.push(plain);
        }
        let known = plans.iter().zip(&per_path);
        let known = known.filter(|(p, _)| p.selector.as_ref().is_none_or(|s| *s == Selector::All));
        let known = known.flat_map(|(p, decls)| {
            let var = p.pattern.variable.as_ref().map(|v| &*v.0);
            decls.keys().map(|n| &**n).chain(var)
        });
        if let Some(name) = circle(&bound, known.collect()) {
            let span = gp.patterns.first().map_or_else(Span::default, |p| p.1);
            return Err(self.locate(
                rule(&format!(
                    "path patterns with a path search prefix read each other's variables: each \
                     selection must be made before the other, and one of them reads '{name}'"
                )),
                span,
            ));
        }
        // Each after those whose elements its conditions read, or before them
        // without these conditions.
        let order = in_order(&bound, &main_slots, start_slot)
            .ok_or_else(|| crate::query::expr::internal("path patterns without an order"))?;
        let mut slotted: Vec<Option<(Search<'_>, SearchPattern)>> =
            bound.into_iter().zip(done).map(Some).collect();
        let mut searches: Vec<(Search<'_>, SearchPattern)> = Vec::with_capacity(order.len());
        for (i, late) in order {
            let Some((mut s, mut plain)) = slotted[i].take() else {
                continue;
            };
            // The expression still has them.
            s.found
                .retain(|e| !e.slots().iter().any(|x| late.contains(x)));
            s.build.predicates.append(&mut s.found);
            if let (false, Some(mark), Some(p)) = (late.is_empty(), s.mark, &mut plain.product) {
                p.fresh.push(mark);
                p.later = Some(Later { reads: late, mark });
            }
            searches.push((s, plain));
        }
        // A node bound before may be NULL, which no pattern matches (rmp
        // #482). An edge pattern fails on it; a node alone has no operator.
        for b in std::iter::once(&mut main).chain(searches.iter_mut().map(|s| &mut s.0.build)) {
            for (i, n) in b.nodes.iter().enumerate() {
                if n.slot < start_slot && !b.edges.iter().any(|e| e.src == i || e.dst == i) {
                    b.predicates
                        .push(Expr::IsNull(Box::new(Expr::Slot(n.slot)), true));
                }
            }
        }
        // The graph pattern's `WHERE`: a conjunct that reads an element
        // inside a path pattern matched on its own, other than its end
        // nodes, or its path, is evaluated after the selection; any other is
        // a predicate of the last pattern among those that bind its slots,
        // which the selection of a selective one commutes with: it is
        // constant over each partition of its paths by end nodes. The
        // slots a subquery reads are not listed (`Expr::slots`), so beside
        // such a pattern a conjunct with one waits until every slot is
        // bound (rmp #472).
        let search_slots: Vec<Vec<Slot>> = searches.iter().map(|s| s.0.build.slots()).collect();
        let internal: Vec<Vec<Slot>> = searches
            .iter()
            .zip(&search_slots)
            .map(|((s, _), slots)| {
                let (a, z) = s.ends;
                slots
                    .iter()
                    .copied()
                    .filter(|s| *s != a && *s != z && !main_slots.contains(s))
                    .collect()
            })
            .collect();
        let owner = |s: Slot| -> usize {
            if main_slots.contains(&s) {
                return 0;
            }
            search_slots
                .iter()
                .position(|ss| ss.contains(&s))
                .map_or(0, |k| k + 1)
        };
        if let Some(w) = &gp.where_clause {
            let e = self.at(w.1, |b| b.bind_condition(w))?;
            for c in e.conjuncts() {
                let slots = c.slots();
                if (!searches.is_empty() && c.has_subquery())
                    || slots.iter().any(|s| internal.iter().any(|i| i.contains(s)))
                {
                    post.push(c);
                    continue;
                }
                match slots.iter().map(|s| owner(*s)).max().unwrap_or(0) {
                    0 => main.predicates.push(c),
                    k => searches[k - 1].0.build.predicates.push(c),
                }
            }
        }
        // Edge uniqueness (ID086): within a pattern, a predicate of it, or a
        // path mode of the path matcher; between a path pattern matched on
        // its own and another pattern, after the selection.
        if different {
            let mut edge_slots: Vec<(Slot, bool, usize)> = Vec::new();
            for (k, b) in std::iter::once(&main)
                .chain(searches.iter().map(|s| &s.0.build))
                .enumerate()
            {
                for e in &b.edges {
                    if !edge_slots.iter().any(|(s, _, _)| *s == e.slot) {
                        edge_slots.push((e.slot, e.rep.is_some(), k));
                    }
                }
                if k > 0 && searches[k - 1].0.product.is_some() {
                    edge_slots.push((searches[k - 1].0.path, true, k));
                }
            }
            self.count_pairs(edge_slots.len())?;
            for (i, &(a, aw, ka)) in edge_slots.iter().enumerate() {
                for &(b, bw, kb) in &edge_slots[i + 1..] {
                    let check = distinct_edges(a, aw, b, bw);
                    if ka != kb {
                        post.push(check);
                    } else if ka == 0 {
                        main.predicates.push(check);
                    } else {
                        searches[ka - 1].0.build.predicates.push(check);
                    }
                }
            }
        }
        let searches = searches
            .into_iter()
            .map(|(s, done)| SearchPattern {
                pattern: s.build.into_pattern(),
                ..done
            })
            .collect();
        let mut pattern = main.into_pattern();
        pattern.searches = searches;
        pattern.post = post;
        self.scope.drain(shadows);
        Ok(pattern)
    }

    /// The variables bound before a graph pattern in `graph` that it declares
    /// and that may hold no element of that graph: those that no pattern of the
    /// graph bound (`FOR x IN nodes MATCH (x)-[]->(y)`, rmp #605). For the
    /// pattern, each is another variable: its value where it is such an
    /// element and NULL where it is not, so the pattern joins with it by
    /// identity. Gives their places in the scope, which hide the first ones;
    /// the caller removes them.
    ///
    /// A variable that is an element in no row is left for
    /// [`Binder::element_var`] to refuse.
    fn join_values(&mut self, declared: &[Decls], graph: usize) -> std::ops::Range<usize> {
        let first = self.scope.len();
        let mut items: Vec<(Slot, Expr)> = Vec::new();
        for (name, (kind, _)) in declared.iter().flatten() {
            let ty = match kind {
                VarKind::Node => Ty::Node,
                VarKind::Edge => Ty::Edge,
                VarKind::Value => continue,
            };
            let Some(of) = self.lookup(name) else {
                continue;
            };
            let info = &self.slots[of];
            let joins = match info.kind {
                VarKind::Value => !self.plain.contains(&of),
                k => k == *kind && info.graph != Some(graph),
            };
            if !joins || self.scope[first..].iter().any(|(n, _)| n == name) {
                continue;
            }
            let slot = self.slot(name, *kind, ty, Some(graph));
            let node = *kind == VarKind::Node;
            let op = GraphOp::Element { node, graph };
            items.push((slot, Expr::Graph(op, vec![Expr::Slot(of)])));
            self.scope.push((name.clone(), slot));
        }
        if !items.is_empty() {
            let output = items.iter().map(|(s, _)| *s).collect();
            self.parts.push(Part::Project(Project {
                items,
                aggregates: Vec::new(),
                post: Vec::new(),
                distinct: false,
                having: None,
                output,
            }));
        }
        first..self.scope.len()
    }

    /// Refuses a path pattern with a path search prefix that chooses among
    /// paths (any but `ALL`) and that shares a variable other than those of
    /// its end nodes, with another path pattern of the graph pattern or with
    /// an earlier statement. Such a prefix chooses among all the paths between
    /// two nodes; a shared element between them would leave it only those that
    /// pass there (rmp #614). `declared`: the variables of each path pattern.
    ///
    /// The names count, not the slots: under `(a) (b)` in one path pattern the
    /// two have one slot, and `b` is no end node of `(a)-[]->(b)-[]->()`.
    ///
    /// Neo4j refuses it between path patterns
    /// (`Clause.checkStrictInteriorVariableOverlap`), not for a variable of an
    /// earlier clause; frogql refuses both (`check_selective_isolation`,
    /// citing ISO/IEC 39075 §16.6).
    ///
    /// # Errors
    ///
    /// 42000 for such a variable.
    fn isolated(&self, plans: &[Planned<'_>], declared: &[Decls]) -> Result<(), Error> {
        let chooses = |p: &Planned<'_>| p.selector.as_ref().is_some_and(|s| *s != Selector::All);
        if !plans.iter().any(chooses) {
            return Ok(());
        }
        let mut uses: BTreeMap<&str, usize> = BTreeMap::new();
        for name in declared.iter().flat_map(|d| d.keys()) {
            *uses.entry(name).or_default() += 1;
        }
        for (p, names) in plans.iter().zip(declared) {
            if !chooses(p) {
                continue;
            }
            let ends = super::automaton::end_names(p.expr);
            let shared = |n: &&str| !ends.contains(n) && (uses.get(n) > Some(&1) || self.taken(n));
            if let Some(name) = names.keys().map(|n| &**n).find(shared) {
                return Err(self.locate(
                    rule(&format!(
                        "the variable '{name}' lies between the ends of a path pattern with a \
                         path search prefix and is also bound outside it; such a path pattern \
                         may share only the variables of its end nodes"
                    )),
                    p.span,
                ));
            }
        }
        Ok(())
    }

    /// Counts the pairs of `n` elements, which grow with its square: a
    /// statement with too many is refused before they are written.
    fn count_pairs(&mut self, n: usize) -> Result<(), Error> {
        self.edge_pairs = self
            .edge_pairs
            .saturating_add(n.saturating_mul(n.saturating_sub(1)) / 2);
        if self.edge_pairs > crate::query::plan::MAX_EDGE_PAIRS {
            return Err(crate::query::plan::too_complex());
        }
        Ok(())
    }

    /// The prefix and the form of path pattern `p`, whose expression without
    /// simplified patterns is `expr`; `all` holds the variables of the graph
    /// pattern. `tested`: only whether there is a match counts, so equal ones
    /// are merged only where a selector counts them. `shared`: the variables
    /// whose value another path pattern can need from this one ([`circle`]).
    ///
    /// # Errors
    ///
    /// The gates; 42000 for a `KEEP` clause beside a prefix, and for walks
    /// without a bound on their length and without a selector.
    fn planned<'a>(
        &mut self,
        Spanned(p, span): &'a Spanned<ast::PathPattern>,
        expr: &'a ast::PathPatternExpr,
        keep: Option<&Spanned<ast::PathPatternPrefix>>,
        different: bool,
        tested: bool,
        (all, shared): (&[&str], &BTreeSet<&str>),
    ) -> Result<Planned<'a>, Error> {
        use ast::PathMode::{Acyclic, Simple, Trail, Walk};
        if p.variable.is_some() {
            gate("G004")?;
        }
        if let (Some(Spanned(_, at)), Some(_)) = (&p.prefix, keep) {
            return Err(self.locate(
                rule("a path pattern with a prefix of its own beside a KEEP clause"),
                *at,
            ));
        }
        let (selector, mode) = match p.prefix.as_ref().or(keep) {
            None => (None, None),
            Some(Spanned(prefix, at)) => self.at(*at, |b| b.selector(prefix))?,
        };
        let walk = !different && matches!(mode, None | Some(Walk));
        if walk && selector.is_none() && super::automaton::endless(expr) {
            return Err(rule(
                "a walk over an unbounded quantifier under REPEATABLE ELEMENTS without a \
                 selector or a restrictive path mode",
            ));
        }
        let merges = (selector.is_some() || !tested) && super::automaton::ambiguous(expr);
        // The join plan binds the first name of a node and compares it with the
        // others that have a slot; the path matcher binds each, so that they
        // are known after it.
        let renames = !shared.is_empty() && super::automaton::renames(expr, shared);
        let form = if !merges && !renames && super::automaton::listed(self, expr, all) {
            let (mut items, mut wheres) = (Vec::new(), Vec::new());
            flatten(expr, false, &mut items, &mut wheres)?;
            let steps = items.iter().any(|i| matches!(i, Item::Rep { .. }));
            let shortest = shortest_step(self, &items, &wheres, selector.as_ref(), different);
            // `None`: only the path matcher follows the mode.
            let distinct = match mode {
                _ if walk && steps && shortest.is_none() => None,
                None | Some(Walk) => Some(Distinct::Nothing),
                Some(Trail) if different => Some(Distinct::Nothing),
                Some(Trail) => Some(Distinct::Edges),
                Some(m @ (Simple | Acyclic)) => match (steps, shortest) {
                    (false, _) => Some(Distinct::Nodes(m == Simple)),
                    (true, None) => None,
                    (true, Some(min)) if min > 0 && m == Acyclic => Some(Distinct::Ends),
                    (true, Some(_)) => Some(Distinct::Nothing),
                },
            };
            distinct.map_or(Form::Product, |d| Form::Listed(items, wheres, d))
        } else {
            Form::Product
        };
        Ok(Planned {
            pattern: p,
            span: *span,
            expr,
            selector,
            mode,
            merges,
            form,
        })
    }

    /// Adds the predicates of `distinct` to `b`, for the path of the slots
    /// `parts`: a node, then an edge and a node per edge pattern, and the walk
    /// alone, which holds its last node, per quantified step.
    fn distinct(
        &mut self,
        distinct: Distinct,
        parts: &[Slot],
        ends: (Slot, Slot),
        b: &mut Build<'_>,
    ) -> Result<(), Error> {
        let never = || Expr::Lit(Value::Bool(false));
        let differ = |a: Slot, b: Slot| {
            if a == b {
                never()
            } else {
                Expr::Cmp(CmpOp::Ne, Box::new(Expr::Slot(a)), Box::new(Expr::Slot(b)))
            }
        };
        match distinct {
            Distinct::Nothing => {}
            Distinct::Ends => b.predicates.push(differ(ends.0, ends.1)),
            Distinct::Nodes(simple) => {
                let nodes: Vec<Slot> = parts.iter().step_by(2).copied().collect();
                self.count_pairs(nodes.len())?;
                for (i, x) in nodes.iter().enumerate() {
                    for (j, y) in nodes.iter().enumerate().skip(i + 1) {
                        if !(simple && i == 0 && j + 1 == nodes.len()) {
                            b.predicates.push(differ(*x, *y));
                        }
                    }
                }
            }
            Distinct::Edges => {
                let edge = |s: &Slot| b.edges.iter().any(|e| e.slot == *s);
                let edges: Vec<Slot> = parts.iter().copied().filter(edge).collect();
                self.count_pairs(edges.len())?;
                let walk = |s: Slot| {
                    b.edges
                        .iter()
                        .position(|e| e.slot == s)
                        .is_some_and(|i| b.bodies.iter().any(|(at, _)| *at == i))
                };
                let mut checks = Vec::new();
                for (i, x) in edges.iter().enumerate() {
                    for y in &edges[i + 1..] {
                        checks.push(if x == y {
                            never()
                        } else {
                            distinct_edges(*x, walk(*x), *y, walk(*y))
                        });
                    }
                }
                b.predicates.extend(checks);
            }
        }
        Ok(())
    }

    /// Binds the conditions of a path pattern matched on its own.
    fn finish_search(
        &mut self,
        s: &mut Search<'_>,
        start_slot: Slot,
        different: bool,
        after: &BTreeSet<Slot>,
        post: &mut Vec<Expr>,
    ) -> Result<SearchPattern, Error> {
        let mut plain = true;
        let mut product = None;
        let selective = s.selector != Selector::All;
        let own: BTreeSet<Slot> = s.build.slots().into_iter().collect();
        let foreign = |x: &Slot| after.contains(x) && !own.contains(x);
        if let Some((expr, sources, unbounded)) = &mut s.product {
            let restrictive = s.mode.filter(|m| *m != ast::PathMode::Walk);
            let modes: Vec<ast::PathMode> = restrictive
                .into_iter()
                .chain(different.then_some(ast::PathMode::Trail))
                .collect();
            let mut c = Conditions {
                sources: std::mem::take(sources).into_iter(),
                start: start_slot,
                path: s.path,
                strict: selective || restrictive.is_some(),
                definite: BTreeSet::new(),
                unbounded: if selective && modes.is_empty() {
                    std::mem::take(unbounded)
                } else {
                    BTreeSet::new()
                },
            };
            self.conditions(expr, &mut c)?;
            if !selective {
                // Nothing is chosen among its paths, so a condition that reads
                // what another path pattern binds can wait for that one.
                super::automaton::wait(expr, &foreign, post);
            }
            expr.walk(&mut |e| {
                s.reads
                    .extend(e.checks().iter().flat_map(|c| c.reads.iter().copied()));
            });
            // What a node pattern at an end says of its node also finds it.
            for first in [true, false] {
                if let Some((_, own)) = end_node(expr, first) {
                    s.found.extend(own);
                }
            }
            let named = |s: &Slot| !self.slots[*s].name.starts_with('$');
            product = Some(Box::new(Product {
                merges: s.merges,
                named: expr.slots().into_iter().filter(named).collect(),
                fresh: {
                    let mut all: BTreeSet<Slot> = BTreeSet::new();
                    expr.walk(&mut |e| {
                        if let PathExpr::Quant { inner, .. } = e {
                            all.extend(inner);
                        }
                    });
                    all.extend(expr.slots());
                    all.into_iter().filter(|s| *s >= start_slot).collect()
                },
                expr: expr.clone(),
                modes,
                later: None,
            }));
        } else {
            for c in self.finish_build(&mut s.build, start_slot)? {
                if c.reads.contains(&s.path) {
                    return Err(rule(
                        "a path pattern condition reads the path variable of its own path \
                         pattern",
                    ));
                }
                if !selective && c.reads.iter().any(foreign) {
                    // `ALL` chooses nothing either.
                    post.push(c.expr);
                    continue;
                }
                let other = |r: &Slot| own.contains(r) && *r != s.ends.0 && *r != s.ends.1;
                plain &= !c.reads.iter().any(other);
                s.reads.extend(&c.reads);
                s.build.predicates.push(c.expr);
            }
        }
        Ok(SearchPattern {
            pattern: Build::default().into_pattern(),
            selector: s.selector.clone(),
            ends: s.ends,
            path: s.path,
            plain,
            product,
        })
    }

    /// The selector of a path search prefix, `None` for `ALL` (G015),
    /// which keeps every path, and the path mode of a prefix (G010–G013).
    fn selector(
        &mut self,
        prefix: &ast::PathPatternPrefix,
    ) -> Result<(Option<Selector>, Option<ast::PathMode>), Error> {
        let search = match prefix {
            ast::PathPatternPrefix::PathMode(m) => {
                gate(mode_code(*m))?;
                return Ok((None, Some(*m)));
            }
            ast::PathPatternPrefix::PathSearch(s) => s,
        };
        gate("G005")?;
        let mode = |m: &Option<Spanned<ast::PathMode>>| match m {
            Some(Spanned(m, _)) => gate(mode_code(*m)).map(|()| Some(*m)),
            None => Ok(None),
        };
        Ok(match search {
            ast::PathSearch::All(m) => {
                gate("G015")?;
                (None, mode(m)?)
            }
            ast::PathSearch::Any { number, mode: m } => {
                gate("G016")?;
                let k = self.path_count(number.as_ref())?;
                (Some(Selector::Any(k)), mode(m)?)
            }
            ast::PathSearch::AllShortest(m) => {
                gate("G017")?;
                (Some(Selector::AllShortest), mode(m)?)
            }
            ast::PathSearch::AnyShortest(m) => {
                gate("G018")?;
                (Some(Selector::AnyShortest), mode(m)?)
            }
            ast::PathSearch::CountedShortest { number, mode: m } => {
                gate("G019")?;
                let k = self.path_count(Some(number))?;
                (Some(Selector::Shortest(k)), mode(m)?)
            }
            ast::PathSearch::CountedShortestGroup { number, mode: m } => {
                gate("G020")?;
                let k = self.path_count(number.as_ref())?;
                (Some(Selector::ShortestGroups(k)), mode(m)?)
            }
        })
    }

    /// The number of paths or groups of a selector: 1 when absent, an
    /// `INT64` literal or a parameter (checked when the statement runs).
    ///
    /// # Errors
    ///
    /// 22G0F, "invalid number of paths or groups", for a literal 0
    /// (gql-compat `condition/22g0f/zero-paths-requested`); the literal
    /// forms' gates and 22003 as for a quantifier bound.
    fn path_count(&mut self, n: Option<&Spanned<ast::NonNegativeInteger>>) -> Result<Expr, Error> {
        let Some(Spanned(n, span)) = n else {
            return Ok(Expr::Lit(Value::Int(1)));
        };
        self.at(*span, |b| match n {
            ast::NonNegativeInteger::Integer(i) => {
                let v = bound_value(i)?;
                if v == 0 {
                    return Err(Error::new(
                        codes::C22G0F,
                        "data exception: invalid number of paths or groups: 0",
                    ));
                }
                Ok(Expr::Lit(Value::Int(v as i64)))
            }
            ast::NonNegativeInteger::Parameter(p) => Ok(b.parameter(p)),
        })
    }

    /// A new anonymous node of `b`.
    fn anonymous_node(&mut self, graph: usize, n: &mut Names, b: &mut Build<'_>) -> usize {
        let s = self.hidden(VarKind::Node, Some(graph));
        n.fresh.push(s);
        node_index(&mut b.nodes, s, &n.fresh)
    }

    /// Binds a node part: the slot of its first variable, which the other
    /// node patterns joined to it share (a new name becomes another name
    /// of that slot; a name bound elsewhere adds an equality); returns its
    /// index in `b`.
    fn bind_node<'a>(
        &mut self,
        fillers: &[&'a ast::ElementPatternFiller],
        graph: usize,
        n: &mut Names,
        b: &mut Build<'a>,
    ) -> Result<usize, Error> {
        let mut slot: Option<Slot> = None;
        for f in fillers {
            let Some(Spanned(name, _)) = &f.variable else {
                continue;
            };
            let Some(t) = slot else {
                slot = Some(self.element_var(f, VarKind::Node, graph, n)?);
                continue;
            };
            let known = n.local.iter().any(|(x, _)| x == name)
                || (n.outer.is_none() && self.lookup(name).is_some());
            if known {
                let s = self.element_var(f, VarKind::Node, graph, n)?;
                if s != t {
                    b.predicates.push(Expr::Cmp(
                        CmpOp::Eq,
                        Box::new(Expr::Slot(t)),
                        Box::new(Expr::Slot(s)),
                    ));
                }
            } else {
                self.check_inner(name, n)?;
                n.local.push((name.clone(), t));
            }
        }
        let slot = match slot {
            Some(s) => s,
            None => {
                let s = self.hidden(VarKind::Node, Some(graph));
                n.fresh.push(s);
                s
            }
        };
        for f in fillers {
            b.pending.push((slot, VarKind::Node, f));
        }
        Ok(node_index(&mut b.nodes, slot, &n.fresh))
    }

    /// Fails with 42000 when `name`, an element variable of a pattern, is a
    /// binding variable definition: a pattern does not join with one.
    fn undefined_here(&self, name: &str) -> Result<(), Error> {
        if self.lookup(name).is_none() && self.constant(name).is_some() {
            return Err(rule(&format!("the variable '{name}' is already bound")));
        }
        Ok(())
    }

    /// Fails with 42000 when `name`, declared inside a quantified path
    /// primary, is also declared outside it or by an earlier statement:
    /// an implicit join on a group variable ([GPML] §4.6).
    fn check_inner(&self, name: &str, n: &Names) -> Result<(), Error> {
        if let Some(outer) = &n.outer
            && (outer.iter().any(|x| &**x == name) || self.taken(name))
        {
            return Err(rule(&format!(
                "an implicit join on the group variable '{name}'"
            )));
        }
        Ok(())
    }

    /// Attaches connector `c` from node `src` to node `dst` of `b` and
    /// appends its path parts.
    fn close<'a>(
        &mut self,
        c: Conn<'a>,
        src: usize,
        dst: usize,
        n: &Names,
        b: &mut Build<'a>,
        parts: &mut Vec<Slot>,
    ) {
        match c {
            Conn::Edge(slot, f, dir) => {
                // An edge pointing left points right from the next node.
                let (s, d, dirs) = if dir == Dirs::LEFT {
                    (dst, src, Dirs::RIGHT)
                } else {
                    (src, dst, dir)
                };
                b.edges.push(PEdge {
                    slot,
                    src: s,
                    dst: d,
                    ty: None,
                    bound: !n.fresh.contains(&slot),
                    dirs,
                    rep: None,
                });
                b.pending.push((slot, VarKind::Edge, f));
                parts.push(slot);
                parts.push(b.nodes[dst].slot);
            }
            Conn::Rep(body) => {
                b.edges.push(PEdge {
                    slot: body.slot,
                    src,
                    dst,
                    ty: None,
                    bound: false,
                    dirs: Dirs::RIGHT,
                    rep: None,
                });
                parts.push(body.slot);
                b.bodies.push((b.edges.len() - 1, *body));
            }
        }
    }

    /// Binds the parts of one path pattern into `b` (module
    /// documentation): a path that starts or ends with an edge or a
    /// quantified path primary gets an anonymous node there, as does a
    /// connector directly followed by another; two adjacent edge patterns
    /// are G047. Returns the indexes of its first and last nodes and its
    /// path parts ([`Pattern::paths`]).
    fn bind_items<'a>(
        &mut self,
        items: &[Item<'a>],
        graph: usize,
        n: &mut Names,
        b: &mut Build<'a>,
    ) -> Result<(usize, usize, Vec<Slot>), Error> {
        let mut parts: Vec<Slot> = Vec::new();
        let mut first: Option<usize> = None;
        let mut prev: Option<usize> = None;
        let mut open: Option<Conn<'a>> = None;
        // The node a connector starts from: the previous node, or a new
        // anonymous one at the start of the path.
        let from = |me: &mut Self,
                    prev: &mut Option<usize>,
                    b: &mut Build<'a>,
                    n: &mut Names,
                    parts: &mut Vec<Slot>,
                    first: &mut Option<usize>|
         -> usize {
            if let Some(p) = *prev {
                return p;
            }
            let a = me.anonymous_node(graph, n, b);
            parts.push(b.nodes[a].slot);
            *first = Some(a);
            *prev = Some(a);
            a
        };
        for item in items {
            match item {
                Item::Node { fillers, .. } => {
                    let idx = self.bind_node(fillers, graph, n, b)?;
                    match open.take() {
                        Some(c) => {
                            let src = from(self, &mut prev, b, n, &mut parts, &mut first);
                            self.close(c, src, idx, n, b, &mut parts);
                        }
                        None => {
                            parts.push(b.nodes[idx].slot);
                            first = Some(idx);
                        }
                    }
                    prev = Some(idx);
                }
                Item::Edge(f, dir) => {
                    let src = from(self, &mut prev, b, n, &mut parts, &mut first);
                    if let Some(c) = open.take() {
                        if matches!(c, Conn::Edge(..)) {
                            gate("G047")?;
                        }
                        let h = self.anonymous_node(graph, n, b);
                        self.close(c, src, h, n, b, &mut parts);
                        prev = Some(h);
                    }
                    let slot = self.element_var(f, VarKind::Edge, graph, n)?;
                    open = Some(Conn::Edge(slot, f, *dir));
                }
                Item::Rep { body, min, max } => {
                    let src = from(self, &mut prev, b, n, &mut parts, &mut first);
                    if let Some(c) = open.take() {
                        let h = self.anonymous_node(graph, n, b);
                        self.close(c, src, h, n, b, &mut parts);
                        prev = Some(h);
                    }
                    let body = self.bind_rep(*body, *min, *max, graph, n)?;
                    open = Some(Conn::Rep(Box::new(body)));
                }
            }
        }
        if let Some(c) = open.take() {
            let src = prev.expect("a connector follows a node");
            let h = self.anonymous_node(graph, n, b);
            self.close(c, src, h, n, b, &mut parts);
            prev = Some(h);
        }
        match (first, prev) {
            (Some(f), Some(l)) => Ok((f, l, parts)),
            _ => Err(rule("an empty path pattern")),
        }
    }

    /// Binds a quantified path primary (G035, G036): its iteration as a
    /// pattern of its own with its own slots, a list slot per variable it
    /// declares (a group variable, [GPML] §4.4), and the slot of the walk
    /// it matches.
    fn bind_rep<'a>(
        &mut self,
        body: Body<'a>,
        min: u64,
        max: Option<u64>,
        graph: usize,
        n: &mut Names,
    ) -> Result<BodyBuild<'a>, Error> {
        let mut build = Build::default();
        let items: Vec<Item<'a>> = match body {
            Body::Edge(f, dir) => vec![
                Item::Node {
                    fillers: Vec::new(),
                    open: false,
                },
                Item::Edge(f, dir),
                Item::Node {
                    fillers: Vec::new(),
                    open: false,
                },
            ],
            Body::Path(e, w) => {
                let mut v = Vec::new();
                flatten(e, true, &mut v, &mut build.wheres)?;
                build.wheres.extend(w);
                v
            }
        };
        let mut inner = Names {
            local: Vec::new(),
            fresh: Vec::new(),
            outer: Some(n.local.iter().map(|(x, _)| x.clone()).collect()),
        };
        let (first, last, walk) = self.bind_items(&items, graph, &mut inner, &mut build)?;
        if build.edges.is_empty() {
            return Err(rule(
                "a quantified path pattern must contain an edge pattern",
            ));
        }
        let mut groups = Vec::new();
        for (name, s) in &inner.local {
            if n.local.iter().any(|(x, _)| x == name) {
                return Err(rule(&format!(
                    "an implicit join on the group variable '{name}'"
                )));
            }
            let g = self.slot(name, VarKind::Value, Ty::Any, None);
            self.slots[g].degree = Degree::Group;
            n.local.push((name.clone(), g));
            n.fresh.push(g);
            self.note_group(g, *s, build.nodes[first].slot)?;
            groups.push((*s, g));
        }
        let slot = self.hidden(VarKind::Value, None);
        n.fresh.push(slot);
        Ok(BodyBuild {
            entry: build.nodes[first].slot,
            exit: build.nodes[last].slot,
            build,
            names: inner.local,
            min,
            max,
            walk,
            groups,
            slot,
        })
    }

    /// Binds the conditions of `b`, which it returns, and those of its
    /// quantified steps' bodies, and attaches each body to its step.
    fn finish_build(&mut self, b: &mut Build<'_>, start_slot: Slot) -> Result<Vec<Check>, Error> {
        let checks = self.build_checks(b, start_slot)?;
        for (idx, mut body) in std::mem::take(&mut b.bodies) {
            // The body's names shadow the group variables of the same
            // names while its predicates bind.
            let depth = self.scope.len();
            self.scope.extend(body.names.iter().cloned());
            let r = self.build_checks(&mut body.build, start_slot);
            self.scope.truncate(depth);
            let inside = body.build.slots();
            for c in r? {
                // [`super::automaton::listed`] left such a pattern to the
                // path matcher.
                if c.reads
                    .iter()
                    .any(|s| *s >= start_slot && !inside.contains(s))
                {
                    return Err(crate::query::expr::internal(
                        "an iteration that reads an element outside it",
                    ));
                }
                body.build.predicates.push(c.expr);
            }
            // The edges of one iteration are distinct (ID086).
            let es: Vec<Slot> = body.build.edges.iter().map(|e| e.slot).collect();
            for (i, x) in es.iter().enumerate() {
                for y in &es[i + 1..] {
                    body.build
                        .predicates
                        .push(distinct_edges(*x, false, *y, false));
                }
            }
            b.edges[idx].rep = Some(Box::new(Repeat {
                min: body.min,
                max: body.max,
                body: body.build.into_pattern(),
                entry: body.entry,
                exit: body.exit,
                walk: body.walk,
                groups: body.groups,
                shortest: None,
            }));
        }
        Ok(checks)
    }

    /// The conditions of the elements and parentheses of `b`; an edge's
    /// single edge type goes to its edge.
    fn build_checks(&mut self, b: &mut Build<'_>, start_slot: Slot) -> Result<Vec<Check>, Error> {
        let mut out = Vec::new();
        for (slot, kind, f) in std::mem::take(&mut b.pending) {
            let (checks, ty) = self.element_checks(slot, kind, f, start_slot)?;
            if ty.is_some() {
                for e in b.edges.iter_mut().filter(|e| e.slot == slot) {
                    // A second edge pattern of one variable may name another
                    // type: no edge has both.
                    if e.ty.is_some() && e.ty != ty {
                        e.ty = Some(None);
                    } else {
                        e.ty = ty;
                    }
                }
            }
            out.extend(checks);
        }
        for w in std::mem::take(&mut b.wheres) {
            let (x, reads) = self.at(w.1, |b| {
                let r = b.element_value(Slot::MAX, start_slot, w)?;
                b.boolean(&r.0, "WHERE")?;
                Ok(r)
            })?;
            out.extend(split(x, &reads));
        }
        Ok(out)
    }

    /// Binds the conditions of an element pattern: label tests, property
    /// specifications (`=`) and its `WHERE` clause, each with the slots it
    /// reads; one that reads another element of the graph pattern, itself or
    /// in a subquery, is G041. The label expression of an edge that is one
    /// edge type is returned as that type ([`PEdge::ty`]).
    pub(super) fn element_checks(
        &mut self,
        slot: Slot,
        kind: VarKind,
        f: &ast::ElementPatternFiller,
        start_slot: Slot,
    ) -> Result<(Vec<Check>, Option<Option<u64>>), Error> {
        let edge = kind == VarKind::Edge;
        let (mut checks, mut ty) = (Vec::new(), None);
        if let Some(Spanned(l, span)) = &f.label {
            let test = self.at(*span, |b| b.label_test(l, edge))?;
            match &test {
                LabelTest::Label(t) if edge && t.token.is_some() => ty = Some(t.token),
                _ => checks.push(Check {
                    expr: Expr::Labels(Box::new(Expr::Slot(slot)), test),
                    reads: vec![slot],
                }),
            }
        }
        match &f.predicate {
            None => {}
            Some(Spanned(ast::ElementPatternPredicate::Property(pairs), _)) => {
                for Spanned(kv, span) in pairs {
                    let key = self.tok(crate::catalog::TokenKind::PropertyKey, &kv.name.0);
                    let (v, reads) =
                        self.at(*span, |b| b.element_value(slot, start_slot, &kv.value))?;
                    if !reads.is_empty() {
                        self.at(*span, |_| gate("G041"))?;
                    }
                    let expr = Expr::Cmp(
                        CmpOp::Eq,
                        Box::new(Expr::Prop(Box::new(Expr::Slot(slot)), key)),
                        Box::new(v),
                    );
                    // One conjunct.
                    let own = expr.slots();
                    checks.push(Check {
                        expr,
                        reads: BTreeSet::from_iter(own.into_iter().chain(reads))
                            .into_iter()
                            .collect(),
                    });
                }
            }
            Some(Spanned(ast::ElementPatternPredicate::Where(w), span)) => {
                let (e, mut reads) = self.at(*span, |b| b.element_value(slot, start_slot, w))?;
                if !reads.is_empty() {
                    self.at(*span, |_| gate("G041"))?;
                }
                // A subquery may read the element itself.
                reads.push(slot);
                checks.extend(split(e, &reads));
            }
        }
        Ok((checks, ty))
    }

    /// The slot of an element variable of a pattern: an outer variable of
    /// the same kind (an implicit join), a variable this pattern already
    /// declared, or a new one. Inside a quantified path primary
    /// (`n.outer`), only the primary's own variables are joined.
    pub(super) fn element_var(
        &mut self,
        f: &ast::ElementPatternFiller,
        kind: VarKind,
        graph: usize,
        n: &mut Names,
    ) -> Result<Slot, Error> {
        let Some(Spanned(name, span)) = &f.variable else {
            let s = self.hidden(kind, Some(graph));
            n.fresh.push(s);
            return Ok(s);
        };
        let found = n
            .local
            .iter()
            .find(|(x, _)| x == name)
            .map(|(_, s)| *s)
            .or_else(|| {
                if n.outer.is_none() {
                    self.lookup(name)
                } else {
                    None
                }
            });
        if found.is_none() {
            self.at(*span, |b| b.undefined_here(name))?;
            self.at(*span, |b| b.check_inner(name, n))?;
        }
        if let Some(s) = found {
            if self.slots[s].kind != kind {
                // 42000 (DECISION 326 on rmp #43), with the cause Neo4j
                // gives a variable used as another element kind: 22N27,
                // invalid entity type (`SemanticState.implicitVariable`,
                // `SemanticError.invalidEntityType`; DECISION 386 on
                // rmp #52).
                let (was, used) = (kind_name(self.slots[s].kind), kind_name(kind));
                return Err(self.locate(
                    rule(&format!("'{name}' is bound twice, as a {was} and as a {used}"))
                        .caused_by(Error::new(
                            codes::C22N27,
                            format!(
                                "invalid entity type: the variable '{name}' is a {was}, expected a {used}"
                            ),
                        )),
                    *span,
                ));
            }
            return Ok(s);
        }
        let ty = if kind == VarKind::Node {
            Ty::Node
        } else {
            Ty::Edge
        };
        let s = self.slot(name, kind, ty, Some(graph));
        n.fresh.push(s);
        n.local.push((name.clone(), s));
        Ok(s)
    }

    /// Binds the insert path patterns of an `INSERT` in graph `graph`; its
    /// new variables join the scope.
    pub(super) fn bind_insert(
        &mut self,
        patterns: &[Spanned<ast::InsertPathPattern>],
        graph: usize,
    ) -> Result<InsertPattern, Error> {
        let mut out = InsertPattern {
            nodes: Vec::new(),
            edges: Vec::new(),
        };
        let mut local: Vec<(Box<str>, usize)> = Vec::new();
        let mut new_names: Vec<(Box<str>, Slot)> = Vec::new();
        for Spanned(p, pspan) in patterns {
            let mut prev = self.at(p.start.1, |b| {
                // A path of one node inserts it: a bound variable there
                // would insert nothing (rmp #447).
                if let (true, Some(Spanned(name, _))) = (p.steps.is_empty(), &p.start.0.variable)
                    && (b.taken(name) || local.iter().any(|(n, _)| n == name))
                {
                    return Err(rule(&format!("the variable '{name}' is already bound")));
                }
                b.insert_node(&p.start.0, graph, &mut out, &mut local, &mut new_names)
            })?;
            for (Spanned(e, espan), Spanned(n, nspan)) in &p.steps {
                let next = self.at(*nspan, |b| {
                    b.insert_node(n, graph, &mut out, &mut local, &mut new_names)
                })?;
                let ends = match e.direction {
                    ast::EdgeDirection::Right => (prev, next, true),
                    ast::EdgeDirection::Left => (next, prev, true),
                    ast::EdgeDirection::Undirected => {
                        self.at(*espan, |_| gate("GH02"))?;
                        (prev, next, false)
                    }
                    // The grammar has no other one (`GQL.g4`
                    // `insertEdgePattern`).
                    _ => {
                        return Err(self.locate(
                            rule("an inserted edge points right, points left or is undirected"),
                            *espan,
                        ));
                    }
                };
                let edge = self.at(*espan, |b| {
                    b.insert_edge(&e.filler, graph, ends, &mut new_names)
                })?;
                out.edges.push(edge);
                prev = next;
            }
            let _ = pspan;
        }
        self.scope.extend(new_names);
        Ok(out)
    }

    /// The properties given to an element by `INSERT` or `SET v = {…}`; 22G0M
    /// for a key given twice.
    pub(super) fn insert_props(
        &mut self,
        props: Option<&Vec<Spanned<ast::PropertyKeyValuePair>>>,
    ) -> Result<Vec<(Name, Expr)>, Error> {
        let mut out = Vec::new();
        for Spanned(kv, span) in props.into_iter().flatten() {
            let key = self.prop_key(&kv.name.0);
            if out.iter().any(|(k, _): &(Name, Expr)| k.name == key.name) {
                return Err(self.locate(
                    Error::new(
                        codes::C22G0M,
                        format!(
                            "multiple assignments to a graph element property: '{}'",
                            key.name
                        ),
                    ),
                    *span,
                ));
            }
            let v = self.at(*span, |b| b.bind_value(&kv.value))?;
            out.push((key, v));
        }
        Ok(out)
    }

    /// The properties of an element that `INSERT` creates; a value with a
    /// subquery is computed before the statement writes.
    fn new_props(
        &mut self,
        props: Option<&Vec<Spanned<ast::PropertyKeyValuePair>>>,
    ) -> Result<Vec<(Name, Expr)>, Error> {
        let mut out = self.insert_props(props)?;
        self.before_writing(out.iter_mut().map(|(_, e)| e).filter(|e| e.has_subquery()));
        Ok(out)
    }

    fn insert_node(
        &mut self,
        n: &ast::InsertElement,
        graph: usize,
        out: &mut InsertPattern,
        local: &mut Vec<(Box<str>, usize)>,
        new_names: &mut Vec<(Box<str>, Slot)>,
    ) -> Result<usize, Error> {
        let specified = n.labels.is_some() || n.properties.is_some();
        if let Some(Spanned(name, _)) = &n.variable {
            if let Some((_, i)) = local.iter().find(|(x, _)| x == name) {
                if specified {
                    return Err(rule(&format!(
                        "the inserted node '{name}' is given labels or properties twice"
                    )));
                }
                return Ok(*i);
            }
            self.undefined_here(name)?;
            if self.lookup(name).is_some() {
                // A variable that holds a node as a value is one of its rows'
                // nodes too (rmp #615).
                let s = self.element(name)?;
                if self.slots[s].kind == VarKind::Edge {
                    return Err(rule(&format!("'{name}' is not a node variable")));
                }
                if specified {
                    return Err(rule(&format!(
                        "the existing node '{name}' cannot be given labels or properties by INSERT"
                    )));
                }
                out.nodes.push(INode {
                    slot: s,
                    existing: true,
                    labels: Vec::new(),
                    props: Vec::new(),
                });
                local.push((name.clone(), out.nodes.len() - 1));
                return Ok(out.nodes.len() - 1);
            }
            // Not in `local`, so an edge of this INSERT.
            if new_names.iter().any(|(n, _)| n == name) {
                return Err(rule(&format!("'{name}' is not a node variable")));
            }
        }
        let labels: Vec<Name> = n
            .labels
            .iter()
            .flat_map(|Spanned(ls, _)| ls.iter())
            .map(|Spanned(l, _)| self.label(l, false))
            .collect();
        let props = self.new_props(n.properties.as_ref())?;
        let slot = match &n.variable {
            Some(Spanned(name, _)) => {
                let s = self.slot(name, VarKind::Node, Ty::Node, Some(graph));
                new_names.push((name.clone(), s));
                local.push((name.clone(), out.nodes.len()));
                s
            }
            None => self.hidden(VarKind::Node, Some(graph)),
        };
        out.nodes.push(INode {
            slot,
            existing: false,
            labels,
            props,
        });
        Ok(out.nodes.len() - 1)
    }

    /// `src`, `dst` and whether the edge is directed.
    fn insert_edge(
        &mut self,
        e: &ast::InsertElement,
        graph: usize,
        (src, dst, directed): (usize, usize, bool),
        new_names: &mut Vec<(Box<str>, Slot)>,
    ) -> Result<IEdge, Error> {
        let labels: Vec<&Spanned<ast::Ident>> = e
            .labels
            .iter()
            .flat_map(|Spanned(ls, _)| ls.iter())
            .collect();
        let ty = match labels.as_slice() {
            [one] => self.label(&one.0, true),
            [] => {
                return Err(Error::new(
                    codes::C42006,
                    "number of edge labels below supported minimum: an inserted edge has one edge type",
                ));
            }
            _ => {
                return Err(Error::new(
                    codes::C42007,
                    "number of edge labels exceeds supported maximum: an inserted edge has one edge type",
                ));
            }
        };
        let props = self.new_props(e.properties.as_ref())?;
        let slot = match &e.variable {
            Some(Spanned(name, _)) => {
                if self.taken(name) || new_names.iter().any(|(n, _)| n == name) {
                    return Err(rule(&format!("the edge variable '{name}' is bound twice")));
                }
                let s = self.slot(name, VarKind::Edge, Ty::Edge, Some(graph));
                new_names.push((name.clone(), s));
                s
            }
            None => self.hidden(VarKind::Edge, Some(graph)),
        };
        Ok(IEdge {
            slot,
            src,
            dst,
            directed,
            ty,
            props,
        })
    }
}

fn kind_name(k: VarKind) -> &'static str {
    match k {
        VarKind::Node => "node",
        VarKind::Edge => "edge",
        VarKind::Value => "value",
    }
}

/// The index of node `slot` in `nodes`, added if new; a node not in
/// `fresh` was bound by an earlier statement.
fn node_index(nodes: &mut Vec<PNode>, slot: Slot, fresh: &[Slot]) -> usize {
    match nodes.iter().position(|n| n.slot == slot) {
        Some(i) => i,
        None => {
            nodes.push(PNode {
                slot,
                bound: !fresh.contains(&slot),
            });
            nodes.len() - 1
        }
    }
}

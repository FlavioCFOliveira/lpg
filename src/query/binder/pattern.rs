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
//! * **Normalisation** (§6.2): each path pattern is flattened into node
//!   parts, edge patterns and quantified path primaries. A parenthesized
//!   path pattern (G038) is inlined, its boundary node patterns joined to
//!   the node patterns around it (one node with several names becomes one
//!   slot, or an equality when both names were bound before). A path
//!   pattern that starts or ends with an edge or a quantified primary gets
//!   an anonymous node there, as does a connector directly followed by
//!   another; adjacent node patterns (G046) and adjacent edge patterns
//!   (G047) are gated. An edge pointing left (G043) is bound pointing
//!   right from the next node; one of either direction (G043) is marked
//!   [`PEdge::both`].
//! * **Quantified path primaries** (G035, G036; rmp #199) become a
//!   [`Repeat`] step between the node before and the node after them: one
//!   iteration is a pattern of its own, with its own slots, from its first
//!   node to its last; each variable it declares is a group variable, a
//!   list slot of the same name outside it. A quantified edge is the
//!   iteration `() edge ()`. Nested quantifiers are not supported (42001,
//!   cause 51N26), nor are a subpath variable (G048), a path mode (G010–
//!   G013) or a `WHERE` clause (G050) of a parenthesized path pattern.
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
//!   specifications (`=`), element `WHERE` clauses (a reference to another
//!   element of the pattern, also from a subquery, is G041; inside a
//!   quantified primary, also in a property specification, and one that
//!   reads an element of a selective path pattern matched later), and the graph pattern's `WHERE`.

use std::collections::BTreeMap;

use super::Binder;
use super::statements::rule;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::bound::{
    Degree, IEdge, INode, InsertPattern, Name, PEdge, PNode, Pattern, Repeat, SearchPattern,
    Selector, Ty, VarKind,
};
use crate::query::expr::{CmpOp, Expr, LabelTest, Slot};
use crate::query::features::{gate, unsupported};
use crate::query::functions::Func;
use crate::query::span::{Span, Spanned};
use crate::types::Value;

/// A variable's declarations in one path pattern: its kind and degree.
type Decls = BTreeMap<Box<str>, (VarKind, Degree)>;

/// Degree analysis of one path pattern expression (module documentation).
fn degrees(e: &ast::PathPatternExpr, cond: bool, group: bool, out: &mut Decls) {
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
        ast::PathPatternExpr::Grouped(g) => degrees(&g.expr.0, cond, group, out),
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

/// The direction of a bound edge pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    /// `-[]->`.
    Right,
    /// `<-[]-` (G043): bound as an edge pointing right from the next node.
    Left,
    /// `-[]-` and `<-[]->` (G043): either direction.
    Both,
}

/// The direction of an edge pattern, or the gate of its form.
fn direction(d: ast::EdgeDirection, abbreviated: bool) -> Result<Dir, Error> {
    if abbreviated {
        return Err(unsupported("G044"));
    }
    match d {
        ast::EdgeDirection::Right => Ok(Dir::Right),
        ast::EdgeDirection::Left => {
            gate("G043")?;
            Ok(Dir::Left)
        }
        ast::EdgeDirection::LeftOrRight | ast::EdgeDirection::AnyDirection => {
            gate("G043")?;
            Ok(Dir::Both)
        }
        ast::EdgeDirection::Undirected
        | ast::EdgeDirection::LeftOrUndirected
        | ast::EdgeDirection::UndirectedOrRight => Err(unsupported("GH02")),
    }
}

/// The body of a quantified path primary: an edge pattern (G036) or a
/// parenthesized path pattern (G035).
#[derive(Debug, Clone, Copy)]
enum Body<'a> {
    Edge(&'a ast::ElementPatternFiller, Dir),
    Path(&'a ast::PathPatternExpr),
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
    Edge(&'a ast::ElementPatternFiller, Dir),
    /// A quantified path primary.
    Rep {
        body: Body<'a>,
        min: u64,
        max: Option<u64>,
    },
}

/// The gates of a parenthesized path pattern (G038) and of its parts that
/// are not supported: a subpath variable (G048), a path mode (G010–G013)
/// and a `WHERE` clause (G050).
fn group_gates(g: &ast::GroupedPathPattern) -> Result<(), Error> {
    gate("G038")?;
    if g.variable.is_some() {
        return Err(unsupported("G048"));
    }
    if let Some(Spanned(m, _)) = &g.mode {
        return Err(unsupported(mode_code(*m)));
    }
    if g.where_clause.is_some() {
        return Err(unsupported("G050"));
    }
    Ok(())
}

/// The feature code of a path mode.
fn mode_code(m: ast::PathMode) -> &'static str {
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
    match i.radix {
        16 => return Err(unsupported("GL01")),
        8 => return Err(unsupported("GL02")),
        2 => return Err(unsupported("GL03")),
        _ => {}
    }
    let digits: String = i.digits.chars().filter(|c| *c != '_').collect();
    let v = i64::from_str_radix(&digits, i.radix).map_err(|_| {
        Error::new(
            codes::C22003,
            format!("numeric value out of range: {}", i.digits),
        )
    })?;
    Ok(v.unsigned_abs())
}

/// The fewest and most iterations of a quantifier (G060: bounded, G061:
/// unbounded). As Neo4j, an upper bound of 0 and a lower bound above the
/// upper one fail when the statement is compiled
/// (`SemanticPatternCheck.checkQuantifier`, studied only): 42000.
fn bounds(q: &ast::PatternQuantifier) -> Result<(u64, Option<u64>), Error> {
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

/// 42001 with the cause 51N26 for a quantified path pattern inside
/// another: not supported, as in Neo4j ("Quantified path patterns are
/// not allowed to be nested", Cypher Manual, "Quantified path patterns",
/// studied only).
fn nested() -> Error {
    Error::new(
        codes::C42001,
        "feature not supported: a quantified path pattern inside another quantified path pattern",
    )
    .caused_by(Error::new(
        codes::C51N26,
        "nested quantified path patterns are not supported in this version",
    ))
}

/// Appends a node pattern: it joins the node pattern before it only when
/// that one ended a parenthesized path pattern; two adjacent node patterns
/// otherwise need G046.
fn push_node<'a>(out: &mut Vec<Item<'a>>, f: &'a ast::ElementPatternFiller) -> Result<(), Error> {
    if let Some(Item::Node { fillers, open }) = out.last_mut() {
        if !*open {
            return Err(unsupported("G046"));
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

/// Flattens a path pattern expression into its parts (module
/// documentation), with the gates of the constructs that are not
/// supported. `quantified`: inside a quantified path primary.
fn flatten<'a>(
    e: &'a ast::PathPatternExpr,
    quantified: bool,
    out: &mut Vec<Item<'a>>,
) -> Result<(), Error> {
    match e {
        ast::PathPatternExpr::Union(_) => Err(unsupported("G032")),
        ast::PathPatternExpr::Alternation(_) => Err(unsupported("G030")),
        ast::PathPatternExpr::Questioned(_) => Err(unsupported("G037")),
        ast::PathPatternExpr::Simplified(_) => Err(unsupported("G039")),
        ast::PathPatternExpr::Concat(xs) => {
            for Spanned(x, _) in xs {
                flatten(x, quantified, out)?;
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
            group_gates(g)?;
            let mut inner = Vec::new();
            flatten(&g.expr.0, quantified, &mut inner)?;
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
                return Err(nested());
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
                    group_gates(g)?;
                    Body::Path(&g.expr.0)
                }
                ast::PathPatternExpr::Simplified(_) => return Err(unsupported("G039")),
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
struct Names {
    local: Vec<(Box<str>, Slot)>,
    fresh: Vec<Slot>,
    outer: Option<Vec<Box<str>>>,
}

/// A connector waiting for the node after it.
enum Conn<'a> {
    Edge(Slot, &'a ast::ElementPatternFiller, Dir),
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
    predicates: Vec<Expr>,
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

/// The edge uniqueness check (ID086) of two edge slots, each an edge or
/// the walk of a quantified step.
fn distinct_edges(a: Slot, a_walk: bool, b: Slot, b_walk: bool) -> Expr {
    if a_walk || b_walk {
        Expr::Call(Func::EdgesDisjoint, vec![Expr::Slot(a), Expr::Slot(b)])
    } else {
        Expr::Cmp(CmpOp::Ne, Box::new(Expr::Slot(a)), Box::new(Expr::Slot(b)))
    }
}

impl Binder<'_> {
    /// Binds the graph pattern of a `MATCH` in graph `graph`; its
    /// variables join the scope.
    pub(super) fn bind_graph_pattern(
        &mut self,
        gp: &ast::GraphPattern,
        graph: usize,
    ) -> Result<Pattern, Error> {
        if let Some(Spanned(m, span)) = &gp.match_mode {
            let code = match m {
                ast::MatchMode::DifferentEdges => "G002",
                ast::MatchMode::RepeatableElements => "G003",
            };
            return Err(self.locate(unsupported(code), *span));
        }
        if let Some(Spanned(k, span)) = &gp.keep {
            let code = match k {
                ast::PathPatternPrefix::PathMode(_) => "G006",
                ast::PathPatternPrefix::PathSearch(_) => "G007",
            };
            return Err(self.locate(unsupported(code), *span));
        }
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
        let per_path: Vec<Decls> = gp
            .patterns
            .iter()
            .map(|Spanned(p, _)| {
                let mut d = Decls::new();
                degrees(&p.expr.0, false, false, &mut d);
                d
            })
            .collect();
        for (i, decls) in per_path.iter().enumerate() {
            for (name, (_, d)) in decls {
                if *d == Degree::Singleton {
                    continue;
                }
                let elsewhere = per_path
                    .iter()
                    .enumerate()
                    .any(|(j, o)| j != i && o.contains_key(name));
                if elsewhere || self.taken(name) {
                    let what = if *d == Degree::Group {
                        "group variable"
                    } else {
                        "conditional singleton"
                    };
                    return Err(rule(&format!("an implicit join on the {what} '{name}'")));
                }
            }
        }
        // Gates, selectors and the flattened parts of each path pattern.
        let start_slot = self.slots.len();
        let mut flat = Vec::with_capacity(gp.patterns.len());
        for Spanned(p, span) in &gp.patterns {
            let (items, selector) = self.at(*span, |b| {
                if p.variable.is_some() {
                    gate("G004")?;
                }
                let selector = match &p.prefix {
                    None => None,
                    Some(Spanned(prefix, _)) => b.selector(prefix)?,
                };
                let mut items = Vec::new();
                flatten(&p.expr.0, false, &mut items)?;
                Ok((items, selector))
            })?;
            flat.push((p, *span, items, selector));
        }
        // Variables: first every element of every path pattern, so that
        // element predicates can name their own element.
        let mut n = Names {
            local: Vec::new(),
            fresh: Vec::new(),
            outer: None,
        };
        let mut main = Build::default();
        let mut searches: Vec<(Build<'_>, Selector, (Slot, Slot), Slot)> = Vec::new();
        for (p, span, items, selector) in &flat {
            let mut own = Build::default();
            let b = if selector.is_some() {
                &mut own
            } else {
                &mut main
            };
            let (first, last, parts) =
                self.at(*span, |me| me.bind_items(items, graph, &mut n, b))?;
            let ends = (b.nodes[first].slot, b.nodes[last].slot);
            let path = match &p.variable {
                Some(Spanned(name, vspan)) => {
                    if n.local.iter().any(|(x, _)| x == name) || self.taken(name) {
                        return Err(self.locate(
                            rule(&format!("the path variable '{name}' is bound twice")),
                            *vspan,
                        ));
                    }
                    let s = self.slot(name, VarKind::Value, Ty::Any, None);
                    n.local.push((name.clone(), s));
                    n.fresh.push(s);
                    Some(s)
                }
                None => None,
            };
            match selector {
                None => {
                    if let Some(s) = path {
                        main.paths.push((s, parts));
                    }
                }
                Some(sel) => {
                    let s = path.unwrap_or_else(|| self.hidden(VarKind::Value, None));
                    own.paths.push((s, parts));
                    searches.push((own, sel.clone(), ends, s));
                }
            }
        }
        // Under DIFFERENT EDGES (ID086) one edge is never matched twice in
        // one graph-pattern match, so an edge variable of two edge patterns
        // of one graph pattern could never bind. Neo4j rejects it when the
        // statement is compiled ("Cannot use the same relationship variable
        // … for multiple relationships"; openCypher TCK `Match3.feature`
        // [29], RelationshipUniquenessViolation). An edge variable of an
        // earlier statement used by one edge pattern stays a join.
        let all_edges: Vec<&PEdge> = main
            .edges
            .iter()
            .chain(searches.iter().flat_map(|s| s.0.edges.iter()))
            .collect();
        for (i, e) in all_edges.iter().enumerate() {
            if all_edges[..i].iter().any(|o| o.slot == e.slot) {
                let name = self.slots[e.slot].name.clone();
                let span = gp.patterns.first().map_or_else(Span::default, |p| p.1);
                return Err(self.locate(
                    rule(&format!(
                        "the edge variable '{name}' is declared by more than one edge \
                         pattern of one graph pattern"
                    )),
                    span,
                ));
            }
        }
        for (name, slot) in &n.local {
            self.scope.push((name.clone(), *slot));
        }
        // Element predicates.
        // The patterns are matched in this order, so a property
        // specification cannot read an element of a later one.
        let mut later: Vec<Vec<Slot>> = vec![Vec::new()];
        for s in searches.iter().rev() {
            let mut slots = s.0.slots();
            slots.push(s.3);
            slots.extend(later[later.len() - 1].iter().copied());
            later.push(slots);
        }
        let mut own = main.slots();
        let mut unbound = later.pop().unwrap_or_default();
        unbound.retain(|s| !own.contains(s));
        self.finish_build(&mut main, start_slot, &unbound)?;
        for s in &mut searches {
            own.extend(s.0.slots());
            let mut unbound = later.pop().unwrap_or_default();
            unbound.retain(|s| !own.contains(s));
            self.finish_build(&mut s.0, start_slot, &unbound)?;
        }
        // A node bound before may be NULL, which no pattern matches (rmp
        // #482). An edge pattern fails on it; a node alone has no operator.
        for b in std::iter::once(&mut main).chain(searches.iter_mut().map(|s| &mut s.0)) {
            for (i, n) in b.nodes.iter().enumerate() {
                if n.slot < start_slot && !b.edges.iter().any(|e| e.src == i || e.dst == i) {
                    b.predicates
                        .push(Expr::IsNull(Box::new(Expr::Slot(n.slot)), true));
                }
            }
        }
        // The graph pattern's `WHERE`: a conjunct that reads an element
        // inside a selective path pattern, other than its end nodes, or
        // its path, is evaluated after the selection; any other is a
        // predicate of the last pattern among those that bind its slots,
        // which the selection of a selective one commutes with: it is
        // constant over each partition of its paths by end nodes. The
        // slots a subquery reads are not listed (`Expr::slots`), so beside
        // a selective pattern a conjunct with one waits until every slot
        // is bound (rmp #472).
        let main_slots = main.slots();
        let internal: Vec<Vec<Slot>> = searches
            .iter()
            .map(|(b, _, (a, z), _)| {
                b.slots()
                    .into_iter()
                    .filter(|s| s != a && s != z && !main_slots.contains(s))
                    .collect()
            })
            .collect();
        let search_slots: Vec<Vec<Slot>> = searches.iter().map(|s| s.0.slots()).collect();
        let owner = |s: Slot| -> usize {
            if main_slots.contains(&s) {
                return 0;
            }
            search_slots
                .iter()
                .position(|ss| ss.contains(&s))
                .map_or(0, |k| k + 1)
        };
        let mut post = Vec::new();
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
                    k => searches[k - 1].0.predicates.push(c),
                }
            }
        }
        // Edge uniqueness (ID086): within a pattern, a predicate of it;
        // between a selective path pattern and another pattern, after the
        // selection.
        let mut edge_slots: Vec<(Slot, bool, usize)> = Vec::new();
        for (k, b) in std::iter::once(&main)
            .chain(searches.iter().map(|s| &s.0))
            .enumerate()
        {
            for e in &b.edges {
                if !edge_slots.iter().any(|(s, _, _)| *s == e.slot) {
                    edge_slots.push((e.slot, e.rep.is_some(), k));
                }
            }
        }
        // The pairs grow with the square of the edges: a statement with too
        // many is refused before they are written.
        let n = edge_slots.len();
        self.edge_pairs = self
            .edge_pairs
            .saturating_add(n.saturating_mul(n.saturating_sub(1)) / 2);
        if self.edge_pairs > crate::query::plan::MAX_EDGE_PAIRS {
            return Err(crate::query::plan::too_complex());
        }
        for (i, &(a, aw, ka)) in edge_slots.iter().enumerate() {
            for &(b, bw, kb) in &edge_slots[i + 1..] {
                let check = distinct_edges(a, aw, b, bw);
                if ka != kb {
                    post.push(check);
                } else if ka == 0 {
                    main.predicates.push(check);
                } else {
                    searches[ka - 1].0.predicates.push(check);
                }
            }
        }
        let searches = searches
            .into_iter()
            .map(|(b, selector, ends, path)| SearchPattern {
                pattern: b.into_pattern(),
                selector,
                ends,
                path,
            })
            .collect();
        let mut pattern = main.into_pattern();
        pattern.searches = searches;
        pattern.post = post;
        Ok(pattern)
    }

    /// The selector of a path search prefix, `None` for `ALL` (G015),
    /// which keeps every path; a path mode prefix is gated (G010–G013).
    fn selector(&mut self, prefix: &ast::PathPatternPrefix) -> Result<Option<Selector>, Error> {
        let search = match prefix {
            ast::PathPatternPrefix::PathMode(m) => return Err(unsupported(mode_code(*m))),
            ast::PathPatternPrefix::PathSearch(s) => s,
        };
        gate("G005")?;
        let mode = |m: &Option<Spanned<ast::PathMode>>| match m {
            Some(Spanned(m, _)) => Err(unsupported(mode_code(*m))),
            None => Ok(()),
        };
        Ok(match search {
            ast::PathSearch::All(m) => {
                mode(m)?;
                gate("G015")?;
                None
            }
            ast::PathSearch::Any { number, mode: m } => {
                mode(m)?;
                gate("G016")?;
                Some(Selector::Any(self.path_count(number.as_ref())?))
            }
            ast::PathSearch::AllShortest(m) => {
                mode(m)?;
                gate("G017")?;
                Some(Selector::AllShortest)
            }
            ast::PathSearch::AnyShortest(m) => {
                mode(m)?;
                gate("G018")?;
                Some(Selector::AnyShortest)
            }
            ast::PathSearch::CountedShortest { number, mode: m } => {
                mode(m)?;
                gate("G019")?;
                Some(Selector::Shortest(self.path_count(Some(number))?))
            }
            ast::PathSearch::CountedShortestGroup { number, mode: m } => {
                mode(m)?;
                gate("G020")?;
                Some(Selector::ShortestGroups(self.path_count(number.as_ref())?))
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
                let (s, d) = if dir == Dir::Left {
                    (dst, src)
                } else {
                    (src, dst)
                };
                b.edges.push(PEdge {
                    slot,
                    src: s,
                    dst: d,
                    ty: None,
                    bound: !n.fresh.contains(&slot),
                    both: dir == Dir::Both,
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
                    both: false,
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
                            return Err(unsupported("G047"));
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
            Body::Path(e) => {
                let mut v = Vec::new();
                flatten(e, true, &mut v)?;
                v
            }
        };
        let mut inner = Names {
            local: Vec::new(),
            fresh: Vec::new(),
            outer: Some(n.local.iter().map(|(x, _)| x.clone()).collect()),
        };
        let mut build = Build::default();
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

    /// Binds the element predicates of `b` and of its quantified steps'
    /// bodies, and attaches each body to its step. `unbound` holds the slots
    /// of the path patterns matched after `b`.
    fn finish_build(
        &mut self,
        b: &mut Build<'_>,
        start_slot: Slot,
        unbound: &[Slot],
    ) -> Result<(), Error> {
        let pending = std::mem::take(&mut b.pending);
        let preds = self.element_predicates(pending, &mut b.edges, start_slot, Some(unbound))?;
        b.predicates.extend(preds);
        for (idx, mut body) in std::mem::take(&mut b.bodies) {
            // The body's names shadow the group variables of the same
            // names while its predicates bind.
            let depth = self.scope.len();
            self.scope.extend(body.names.iter().cloned());
            let pending = std::mem::take(&mut body.build.pending);
            let r = self.element_predicates(pending, &mut body.build.edges, start_slot, None);
            self.scope.truncate(depth);
            body.build.predicates.extend(r?);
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
        Ok(())
    }

    /// Binds element predicates: label tests (an edge's single edge type
    /// goes to its edge), property specifications (`=`) and element
    /// `WHERE` clauses. A predicate that reads another element of the
    /// graph pattern, itself or in a subquery, is G041: for a `WHERE`
    /// clause; for a property specification that reads one of `unbound`,
    /// the elements matched later; and inside a quantified path primary
    /// (`unbound` is `None`) for any property specification, whose
    /// iteration cannot read the elements around it.
    fn element_predicates(
        &mut self,
        pending: Vec<(Slot, VarKind, &ast::ElementPatternFiller)>,
        edges: &mut [PEdge],
        start_slot: Slot,
        unbound: Option<&[Slot]>,
    ) -> Result<Vec<Expr>, Error> {
        let mut predicates = Vec::new();
        for (slot, kind, f) in pending {
            let edge = kind == VarKind::Edge;
            if let Some(Spanned(l, span)) = &f.label {
                let test = self.at(*span, |b| b.label_test(l, edge))?;
                match (&test, edge) {
                    (LabelTest::Label(t), true) if t.token.is_some() => {
                        for e in edges.iter_mut().filter(|e| e.slot == slot) {
                            e.ty = Some(t.token);
                        }
                    }
                    _ => predicates.push(Expr::Labels(Box::new(Expr::Slot(slot)), test)),
                }
            }
            match &f.predicate {
                None => {}
                Some(Spanned(ast::ElementPatternPredicate::Property(pairs), _)) => {
                    for Spanned(kv, span) in pairs {
                        let key = self.tok(crate::catalog::TokenKind::PropertyKey, &kv.name.0);
                        let (v, foreign) =
                            self.at(*span, |b| b.element_value(slot, start_slot, &kv.value))?;
                        if foreign
                            .iter()
                            .any(|s| unbound.is_none_or(|u| u.contains(s)))
                        {
                            return Err(self.locate(unsupported("G041"), *span));
                        }
                        predicates.push(Expr::Cmp(
                            CmpOp::Eq,
                            Box::new(Expr::Prop(Box::new(Expr::Slot(slot)), key)),
                            Box::new(v),
                        ));
                    }
                }
                Some(Spanned(ast::ElementPatternPredicate::Where(w), span)) => {
                    let (e, foreign) = self.at(*span, |b| b.element_value(slot, start_slot, w))?;
                    if !foreign.is_empty() {
                        return Err(self.locate(unsupported("G041"), *span));
                    }
                    predicates.extend(e.conjuncts());
                }
            }
        }
        Ok(predicates)
    }

    /// The slot of an element variable of a pattern: an outer variable of
    /// the same kind (an implicit join), a variable this pattern already
    /// declared, or a new one. Inside a quantified path primary
    /// (`n.outer`), only the primary's own variables are joined.
    fn element_var(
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
                let (src, dst) = match e.direction {
                    ast::EdgeDirection::Right => (prev, next),
                    ast::EdgeDirection::Left => (next, prev),
                    ast::EdgeDirection::Undirected => {
                        return Err(self.locate(unsupported("GH02"), *espan));
                    }
                    _ => return Err(self.locate(unsupported("G043"), *espan)),
                };
                let edge = self.at(*espan, |b| {
                    b.insert_edge(&e.filler, graph, src, dst, &mut new_names)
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
            if let Some(s) = self.lookup(name) {
                if self.slots[s].kind != VarKind::Node {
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

    fn insert_edge(
        &mut self,
        e: &ast::InsertElement,
        graph: usize,
        src: usize,
        dst: usize,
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

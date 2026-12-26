//! Binding of the path patterns that the path matcher runs (rmp
//! #570–#574; [`crate::query::plan::product`]): those that a list of nodes,
//! edges and quantified steps cannot express.
//!
//! * **Which ones** ([`listed`]): a union or alternation (G030–G033), a
//!   questioned path (G037), a quantifier inside another, a parenthesized
//!   path pattern with a path mode (G049) or a subpath variable (G048), and
//!   an iteration that reads an element outside it (G041, G051). Also a list
//!   whose equal matches must be merged ([`ambiguous`]).
//! * **Two passes.** The first ([`Binder::draft`]) gives every variable its
//!   slot and degree. The second ([`Binder::conditions`]) binds the
//!   conditions, when every variable of the graph pattern has its slot; it
//!   visits the expression in the same order, so the sources of the
//!   conditions wait in one list.
//! * **Degrees** ([GPML] §4.4, §4.6). In a concatenation only singletons may
//!   be declared twice (an equality). An operand of a union that declares a
//!   variable of another operand gives it the same slot; both must declare
//!   it as a group variable or neither. A variable that not every operand
//!   declares, or one under `?`, is NULL where it is not declared. A
//!   quantifier makes a list of each variable of its iteration, a list of
//!   lists for a group variable inside it.
//! * **Conditions** read any variable of the graph pattern. In a selective
//!   path pattern, or inside a restrictive path mode, the variable must be
//!   bound in every match in which the condition is tested ([GPML] §5.3).

use std::collections::{BTreeMap, BTreeSet};

use super::Binder;
use super::pattern::{Decls, Names, bounds, direction, mode_code};
use super::statements::rule;
use crate::error::Error;
use crate::query::ast::{self, PathMode, PathPatternExpr};
use crate::query::bound::{Check, Degree, PathExpr, Ty, VarKind};
use crate::query::expr::{Expr, Slot};
use crate::query::features::gate;
use crate::query::span::Spanned;

/// What the second pass binds, in the order the first pass met it.
pub(super) enum Source<'a> {
    /// The label, the properties and the `WHERE` clause of an element.
    Element(&'a ast::ElementPatternFiller),
    /// The `WHERE` clause of a [`PathExpr::Group`], if it has one.
    Where(Option<&'a Spanned<ast::Expr>>),
    /// The variables of an iteration, visible in it.
    Iteration(Vec<(Box<str>, Slot)>),
}

/// The first pass over a path pattern.
pub(super) struct Draft<'a> {
    pub(super) graph: usize,
    /// Whether two edge patterns cannot match one edge (DIFFERENT EDGES).
    pub(super) different: bool,
    pub(super) sources: Vec<Source<'a>>,
    /// The slots whose values have no bound on their length: a list or a
    /// path over an unbounded quantifier.
    pub(super) unbounded: BTreeSet<Slot>,
}

/// The second pass over a path pattern.
pub(super) struct Conditions<I> {
    pub(super) sources: I,
    /// The first slot of the graph pattern.
    pub(super) start: Slot,
    /// The slot of the path variable of the path pattern.
    pub(super) path: Slot,
    /// Whether the variables read must be bound in every match.
    pub(super) strict: bool,
    /// The slots bound in every match of an enclosing part.
    pub(super) definite: BTreeSet<Slot>,
    /// The slots no condition may read: those of unbounded length, in a
    /// selection over walks, whose search would not end.
    pub(super) unbounded: BTreeSet<Slot>,
}

/// The fewest edges of a match of `e`.
fn shortest(e: &PathPatternExpr) -> u64 {
    match e {
        PathPatternExpr::Union(xs) | PathPatternExpr::Alternation(xs) => {
            xs.iter().map(|x| shortest(&x.0)).min().unwrap_or(0)
        }
        PathPatternExpr::Concat(xs) => xs
            .iter()
            .fold(0, |n: u64, x| n.saturating_add(shortest(&x.0))),
        PathPatternExpr::Quantified { path, quantifier } => {
            let min = bounds(&quantifier.0).map_or(0, |(min, _)| min);
            shortest(&path.0).saturating_mul(min)
        }
        PathPatternExpr::Questioned(_) => 0,
        PathPatternExpr::Grouped(g) => shortest(&g.expr.0),
        PathPatternExpr::Element(ast::ElementPattern::Node(_)) | PathPatternExpr::Simplified(_) => {
            0
        }
        PathPatternExpr::Element(ast::ElementPattern::Edge { .. }) => 1,
    }
}

/// Whether the matches of `e` differ in length.
fn varies(e: &PathPatternExpr) -> bool {
    match e {
        PathPatternExpr::Union(xs)
        | PathPatternExpr::Alternation(xs)
        | PathPatternExpr::Concat(xs) => xs.iter().any(|x| varies(&x.0)),
        PathPatternExpr::Quantified { .. } | PathPatternExpr::Questioned(_) => true,
        PathPatternExpr::Grouped(g) => varies(&g.expr.0),
        PathPatternExpr::Element(_) | PathPatternExpr::Simplified(_) => false,
    }
}

/// Whether walks of `e` have no bound on their length: an unbounded
/// quantifier outside every restrictive path mode.
pub(super) fn endless(e: &PathPatternExpr) -> bool {
    match e {
        PathPatternExpr::Union(xs)
        | PathPatternExpr::Alternation(xs)
        | PathPatternExpr::Concat(xs) => xs.iter().any(|x| endless(&x.0)),
        PathPatternExpr::Quantified { path, quantifier } => {
            matches!(bounds(&quantifier.0), Ok((_, None))) || endless(&path.0)
        }
        PathPatternExpr::Questioned(x) => endless(&x.0),
        PathPatternExpr::Grouped(g) => {
            g.mode.as_ref().is_none_or(|m| m.0 == PathMode::Walk) && endless(&g.expr.0)
        }
        PathPatternExpr::Element(_) | PathPatternExpr::Simplified(_) => false,
    }
}

/// Whether `e` is a list of nodes, edges and quantified steps, whose
/// iterations read nothing outside them (module documentation); `all`: the
/// variables of the graph pattern.
pub(super) fn listed(b: &Binder<'_>, e: &PathPatternExpr, all: &[&str]) -> bool {
    fn shape(e: &PathPatternExpr, inside: bool) -> bool {
        match e {
            PathPatternExpr::Concat(xs) => xs.iter().all(|x| shape(&x.0, inside)),
            PathPatternExpr::Element(_) => true,
            PathPatternExpr::Grouped(g) => {
                g.variable.is_none() && g.mode.is_none() && shape(&g.expr.0, inside)
            }
            PathPatternExpr::Quantified { path, .. } => !inside && shape(&path.0, true),
            PathPatternExpr::Union(_)
            | PathPatternExpr::Alternation(_)
            | PathPatternExpr::Questioned(_)
            | PathPatternExpr::Simplified(_) => false,
        }
    }
    fn closed(b: &Binder<'_>, e: &PathPatternExpr, all: &[&str]) -> bool {
        match e {
            PathPatternExpr::Concat(xs) => xs.iter().all(|x| closed(b, &x.0, all)),
            PathPatternExpr::Grouped(g) => closed(b, &g.expr.0, all),
            PathPatternExpr::Quantified { path, .. } => {
                let mut own = Decls::new();
                super::pattern::degrees(&path.0, false, false, &mut own);
                let outside: Vec<&str> = all
                    .iter()
                    .copied()
                    .filter(|n| !own.contains_key(*n))
                    .collect();
                !reads(b, &path.0, &outside)
            }
            _ => true,
        }
    }
    shape(e, false) && closed(b, e, all)
}

/// Whether `e` can match one path in several ways that bind the same variables
/// at the same places, of which one match is kept ([GPML] §6.5): with a union,
/// `?` or a quantifier inside another, and with two quantifiers of no fixed
/// count that can take each other's edges unseen, as in `->*->*`.
///
/// `free` counts those since the last variable outside a quantifier: its place
/// fixes how many edges came before it. A quantifier that declares a variable
/// is not one of them, since the variable's places give its count, and the
/// length of the path gives the count of a single one.
fn splits(e: &PathPatternExpr, inside: bool, free: &mut usize) -> bool {
    match e {
        PathPatternExpr::Union(_)
        | PathPatternExpr::Alternation(_)
        | PathPatternExpr::Questioned(_) => true,
        PathPatternExpr::Concat(xs) => xs.iter().any(|x| splits(&x.0, inside, free)),
        PathPatternExpr::Grouped(g) => splits(&g.expr.0, inside, free),
        PathPatternExpr::Quantified { path, quantifier } => {
            if inside || splits(&path.0, true, free) {
                return true;
            }
            let mut own = Decls::new();
            super::pattern::degrees(&path.0, false, false, &mut own);
            let fixed = matches!(bounds(&quantifier.0), Ok((min, Some(max))) if min == max);
            *free += usize::from(!fixed && own.is_empty());
            *free > 1
        }
        PathPatternExpr::Element(
            ast::ElementPattern::Node(f) | ast::ElementPattern::Edge { filler: f, .. },
        ) => {
            if !inside && f.variable.is_some() {
                *free = 0;
            }
            false
        }
        PathPatternExpr::Simplified(_) => false,
    }
}

/// Whether equal matches of `e` must be merged ([`splits`]).
pub(super) fn ambiguous(e: &PathPatternExpr) -> bool {
    splits(e, false, &mut 0)
}

/// Whether a condition in `e` may name one of `names`, by its text.
pub(super) fn reads(b: &Binder<'_>, e: &PathPatternExpr, names: &[&str]) -> bool {
    let named = |e: &Spanned<ast::Expr>| mentions(b.text_of(e.1), names);
    match e {
        PathPatternExpr::Union(xs)
        | PathPatternExpr::Alternation(xs)
        | PathPatternExpr::Concat(xs) => xs.iter().any(|x| reads(b, &x.0, names)),
        PathPatternExpr::Quantified { path: x, .. } | PathPatternExpr::Questioned(x) => {
            reads(b, &x.0, names)
        }
        PathPatternExpr::Grouped(g) => {
            g.where_clause.as_ref().is_some_and(named) || reads(b, &g.expr.0, names)
        }
        PathPatternExpr::Element(
            ast::ElementPattern::Node(f) | ast::ElementPattern::Edge { filler: f, .. },
        ) => match &f.predicate {
            None => false,
            Some(Spanned(ast::ElementPatternPredicate::Where(w), _)) => named(w),
            Some(Spanned(ast::ElementPatternPredicate::Property(ps), _)) => {
                ps.iter().any(|p| named(&p.0.value))
            }
        },
        PathPatternExpr::Simplified(_) => false,
    }
}

/// Whether the expression text `text` may read one of the variables `names`:
/// a word of it that is one of them and does not follow a period, or a
/// delimited name or a comment, which this does not read. It may say so of a text that
/// reads none, never the other way round.
pub(super) fn mentions(text: &str, names: &[&str]) -> bool {
    let unread = ["\"", "`", "\\", "//", "/*", "--"];
    if text.is_empty() || unread.iter().any(|x| text.contains(x)) {
        return !names.is_empty();
    }
    let word = |c: char| c == '_' || c.is_alphanumeric() || !c.is_ascii();
    let mut before = ' ';
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let len = rest.find(|c| !word(c)).unwrap_or(rest.len());
        if len == 0 {
            if !c.is_whitespace() {
                before = c;
            }
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if before != '.' && names.contains(&&rest[..len]) {
            return true;
        }
        before = ' ';
        rest = &rest[len..];
    }
    false
}

/// The slots bound in every match of `e`, those of iterations aside.
fn definite(e: &PathExpr, out: &mut BTreeSet<Slot>) {
    match e {
        PathExpr::Node { slot, .. } | PathExpr::Edge { slot, .. } => out.extend(*slot),
        PathExpr::Concat(xs) => xs.iter().for_each(|x| definite(x, out)),
        PathExpr::Union { branches, .. } => {
            let mut all: Option<BTreeSet<Slot>> = None;
            for b in branches {
                let mut own = BTreeSet::new();
                definite(b, &mut own);
                all = Some(match all {
                    None => own,
                    Some(a) => a.intersection(&own).copied().collect(),
                });
            }
            out.extend(all.into_iter().flatten());
        }
        PathExpr::Optional(_) => {}
        PathExpr::Quant { groups, .. } => out.extend(groups.iter().map(|(_, g)| *g)),
        PathExpr::Group { path, body, .. } => {
            definite(body, out);
            out.extend(*path);
        }
    }
}

/// The variable of the node at the start (`first`) or at the end of every
/// match of `e`, with the conditions of its patterns there that read nothing
/// else.
pub(super) fn end_node(e: &PathExpr, first: bool) -> Option<(Slot, Vec<Expr>)> {
    match e {
        PathExpr::Node {
            slot: Some(s),
            checks,
        } => {
            let own = checks
                .iter()
                .filter(|c| c.reads.iter().all(|r| r == s) && !c.expr.has_subquery())
                .map(|c| c.expr.clone())
                .collect();
            Some((*s, own))
        }
        PathExpr::Concat(xs) => {
            let mut parts: Vec<&PathExpr> = xs.iter().collect();
            if !first {
                parts.reverse();
            }
            let part = parts
                .into_iter()
                .find(|x| !matches!(x, PathExpr::Node { slot: None, .. }))?;
            end_node(part, first)
        }
        PathExpr::Union { branches, .. } => {
            let mut ends = branches.iter().map(|b| end_node(b, first));
            let (slot, mut own) = ends.next()??;
            for x in ends {
                let (s, other) = x?;
                if s != slot {
                    return None;
                }
                own.retain(|c| other.contains(c));
            }
            Some((slot, own))
        }
        PathExpr::Group { body, .. } => end_node(body, first),
        PathExpr::Node { slot: None, .. }
        | PathExpr::Edge { .. }
        | PathExpr::Optional(_)
        | PathExpr::Quant { .. } => None,
    }
}

/// Moves to `out` the conditions of `e` that read a slot which is `foreign`,
/// except those inside a union, `?` or a quantifier, which only some matches
/// or each iteration must meet.
pub(super) fn wait(e: &mut PathExpr, foreign: &impl Fn(&Slot) -> bool, out: &mut Vec<Expr>) {
    let checks = match e {
        PathExpr::Node { checks, .. } | PathExpr::Edge { checks, .. } => checks,
        PathExpr::Group { body, checks, .. } => {
            wait(body, foreign, out);
            checks
        }
        PathExpr::Concat(xs) => {
            xs.iter_mut().for_each(|x| wait(x, foreign, out));
            return;
        }
        PathExpr::Union { .. } | PathExpr::Optional(_) | PathExpr::Quant { .. } => return,
    };
    let (later, now) = std::mem::take(checks)
        .into_iter()
        .partition(|c: &Check| c.reads.iter().any(foreign));
    *checks = now;
    out.extend(later.into_iter().map(|c: Check| c.expr));
}

/// The nodes that every match of `e` passes, from the first to the last, each
/// with its names: adjacent node patterns are one node. What a quantifier or
/// `?` passes is left out, and of a union only what all its operands say of
/// their end nodes is in.
fn places(e: &PathPatternExpr) -> Vec<BTreeSet<&str>> {
    let between = || vec![BTreeSet::new(), BTreeSet::new()];
    match e {
        PathPatternExpr::Element(ast::ElementPattern::Node(f)) => {
            vec![f.variable.iter().map(|v| &*v.0).collect()]
        }
        PathPatternExpr::Element(ast::ElementPattern::Edge { .. })
        | PathPatternExpr::Quantified { .. }
        | PathPatternExpr::Questioned(_)
        | PathPatternExpr::Simplified(_) => between(),
        PathPatternExpr::Grouped(g) => places(&g.expr.0),
        PathPatternExpr::Concat(xs) => {
            let mut all: Vec<BTreeSet<&str>> = vec![BTreeSet::new()];
            for x in xs {
                let mut own = places(&x.0).into_iter();
                if let (Some(last), Some(first)) = (all.last_mut(), own.next()) {
                    last.extend(first);
                }
                all.extend(own);
            }
            all
        }
        PathPatternExpr::Union(xs) | PathPatternExpr::Alternation(xs) => {
            let mut ends: Option<Vec<BTreeSet<&str>>> = None;
            let mut node = true;
            for x in xs {
                let own = places(&x.0);
                node &= own.len() == 1;
                let (Some(a), Some(z)) = (own.first(), own.last()) else {
                    return between();
                };
                match &mut ends {
                    None => ends = Some(vec![a.clone(), z.clone()]),
                    Some(ends) => {
                        ends[0].retain(|n| a.contains(n));
                        ends[1].retain(|n| z.contains(n));
                    }
                }
            }
            let mut ends = ends.unwrap_or_else(between);
            if node {
                ends.truncate(1);
            }
            ends
        }
    }
}

/// Whether one of `names` is one of several names of a node of `e`.
pub(super) fn renames(e: &PathPatternExpr, names: &BTreeSet<&str>) -> bool {
    places(e)
        .iter()
        .any(|at| at.len() > 1 && !at.is_disjoint(names))
}

/// The names in `e` that are its first or its last node in every match: those
/// at an end, and those of any node that has one of them.
pub(super) fn end_names(e: &PathPatternExpr) -> BTreeSet<&str> {
    let places = places(e);
    let mut at: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, names) in places.iter().enumerate() {
        for n in names {
            at.entry(n).or_default().push(i);
        }
    }
    let mut ends = BTreeSet::new();
    let mut next = vec![0, places.len().saturating_sub(1)];
    while let Some(i) = next.pop() {
        for n in places.get(i).into_iter().flatten() {
            if ends.insert(*n) {
                next.extend(at.remove(n).unwrap_or_default());
            }
        }
    }
    ends
}

impl Binder<'_> {
    /// The first pass (module documentation): `e` with its slots, and the
    /// variables it declares with their degrees.
    ///
    /// # Errors
    ///
    /// The gates of the constructs; 42000 for a variable declared twice where
    /// it cannot be joined, and for an iteration that may take no edge.
    pub(super) fn draft<'a>(
        &mut self,
        e: &'a PathPatternExpr,
        d: &mut Draft<'a>,
        n: &mut Names,
    ) -> Result<(PathExpr, Decls), Error> {
        match e {
            PathPatternExpr::Element(ast::ElementPattern::Node(f)) => {
                let slot = self.draft_element(f, VarKind::Node, d, n)?;
                let expr = PathExpr::Node {
                    slot,
                    checks: Vec::new(),
                };
                Ok((expr, declared(f, VarKind::Node)))
            }
            PathPatternExpr::Element(ast::ElementPattern::Edge {
                direction: dir,
                filler: f,
                abbreviated,
            }) => {
                let dirs = direction(*dir, *abbreviated)?;
                let slot = self.draft_element(f, VarKind::Edge, d, n)?;
                let expr = PathExpr::Edge {
                    slot,
                    dirs,
                    ty: None,
                    checks: Vec::new(),
                };
                Ok((expr, declared(f, VarKind::Edge)))
            }
            PathPatternExpr::Concat(xs) => {
                let mut parts = Vec::with_capacity(xs.len());
                let mut all = Decls::new();
                for Spanned(x, span) in xs {
                    let (part, decls) = self.at(*span, |b| b.draft(x, d, n))?;
                    parts.push(part);
                    self.at(*span, |_| join(&mut all, decls, d.different))?;
                }
                Ok((PathExpr::Concat(parts), all))
            }
            PathPatternExpr::Union(xs) | PathPatternExpr::Alternation(xs) => {
                let multiset = matches!(e, PathPatternExpr::Alternation(_));
                gate(if multiset { "G030" } else { "G032" })?;
                if xs.iter().any(|x| varies(&x.0)) {
                    gate(if multiset { "G031" } else { "G033" })?;
                }
                let mut branches = Vec::with_capacity(xs.len());
                let mut decls = Vec::with_capacity(xs.len());
                for Spanned(x, span) in xs {
                    let (branch, own) = self.at(*span, |b| b.draft(x, d, n))?;
                    branches.push(branch);
                    decls.push(own);
                }
                let all = self.either(decls, n)?;
                Ok((PathExpr::Union { multiset, branches }, all))
            }
            PathPatternExpr::Questioned(x) => {
                gate("G037")?;
                let (body, own) = self.at(x.1, |b| b.draft(&x.0, d, n))?;
                let decls = self.either(vec![own, Decls::new()], n)?;
                Ok((PathExpr::Optional(Box::new(body)), decls))
            }
            PathPatternExpr::Grouped(g) => {
                gate("G038")?;
                let mode = match &g.mode {
                    None => None,
                    Some(Spanned(m, span)) => {
                        self.at(*span, |_| gate("G049").and_then(|()| gate(mode_code(*m))))?;
                        Some(*m)
                    }
                };
                let (body, mut decls) = self.at(g.expr.1, |b| b.draft(&g.expr.0, d, n))?;
                let path = match &g.variable {
                    None => None,
                    Some(Spanned(name, span)) => Some(self.at(*span, |b| {
                        gate("G048")?;
                        let s = b.subpath(name, n)?;
                        let own =
                            Decls::from([(name.clone(), (VarKind::Value, Degree::Singleton))]);
                        join(&mut decls, own, false)?;
                        Ok(s)
                    })?),
                };
                if let Some(p) = path
                    && endless(&g.expr.0)
                    && mode.is_none_or(|m| m == PathMode::Walk)
                {
                    d.unbounded.insert(p);
                }
                if let Some(w) = &g.where_clause {
                    self.at(w.1, |_| gate("G050"))?;
                }
                if mode.is_none() && path.is_none() && g.where_clause.is_none() {
                    return Ok((body, decls));
                }
                d.sources.push(Source::Where(g.where_clause.as_ref()));
                let expr = PathExpr::Group {
                    mode,
                    path,
                    body: Box::new(body),
                    checks: Vec::new(),
                };
                Ok((expr, decls))
            }
            PathPatternExpr::Quantified { path, quantifier } => {
                gate(match &path.0 {
                    PathPatternExpr::Element(ast::ElementPattern::Edge { .. }) => "G036",
                    _ => "G035",
                })?;
                let (min, max) = self.at(quantifier.1, |_| bounds(&quantifier.0))?;
                if shortest(&path.0) == 0 {
                    return Err(rule(
                        "a quantified path pattern must contain an edge pattern",
                    ));
                }
                let at = d.sources.len();
                d.sources.push(Source::Iteration(Vec::new()));
                let mut inner = Names {
                    local: Vec::new(),
                    fresh: Vec::new(),
                    outer: Some(Vec::new()),
                };
                let (body, own) = self.at(path.1, |b| b.draft(&path.0, d, &mut inner))?;
                // Its variables have the lowest slots of the iteration.
                let of = inner.local.first().map_or(0, |(_, s)| *s);
                let mut groups = Vec::with_capacity(inner.local.len());
                for (name, s) in &inner.local {
                    let g = self.group_slot(name, n)?;
                    self.note_group(g, *s, of)?;
                    if max.is_none() || d.unbounded.contains(s) {
                        d.unbounded.insert(g);
                    }
                    groups.push((*s, g));
                }
                d.sources[at] = Source::Iteration(inner.local);
                let decls = own
                    .into_iter()
                    .map(|(name, (kind, _))| (name, (kind, Degree::Group)))
                    .collect();
                let expr = PathExpr::Quant {
                    min,
                    max,
                    body: Box::new(body),
                    inner: inner.fresh,
                    groups,
                };
                Ok((expr, decls))
            }
            PathPatternExpr::Simplified(_) => Err(crate::query::expr::internal(
                "a simplified path pattern that was not written out",
            )),
        }
    }

    /// The slot of an element pattern; `None` for an empty one.
    fn draft_element<'a>(
        &mut self,
        f: &'a ast::ElementPatternFiller,
        kind: VarKind,
        d: &mut Draft<'a>,
        n: &mut Names,
    ) -> Result<Option<Slot>, Error> {
        d.sources.push(Source::Element(f));
        if f.variable.is_none() && f.label.is_none() && f.predicate.is_none() {
            return Ok(None);
        }
        self.element_var(f, kind, d.graph, n).map(Some)
    }

    /// The slot of the subpath variable `name`, that of another operand of
    /// a union when it has one.
    fn subpath(&mut self, name: &str, n: &mut Names) -> Result<Slot, Error> {
        if let Some((_, s)) = n.local.iter().find(|(x, _)| &**x == name) {
            let i = &self.slots[*s];
            if i.kind == VarKind::Value && i.degree != Degree::Group {
                return Ok(*s);
            }
            return Err(rule(&format!("'{name}' is bound twice")));
        }
        if self.taken(name) {
            return Err(rule(&format!("the path variable '{name}' is bound twice")));
        }
        let s = self.slot(name, VarKind::Value, Ty::Any, None);
        n.fresh.push(s);
        n.local.push((name.into(), s));
        Ok(s)
    }

    /// The slot of the list of the variable `name` of an iteration, that of
    /// another operand of a union when it has one.
    fn group_slot(&mut self, name: &str, n: &mut Names) -> Result<Slot, Error> {
        if let Some((_, s)) = n.local.iter().find(|(x, _)| &**x == name) {
            if self.slots[*s].degree == Degree::Group {
                return Ok(*s);
            }
            return Err(rule(&format!(
                "an implicit join on the group variable '{name}'"
            )));
        }
        let g = self.slot(name, VarKind::Value, Ty::Any, None);
        self.slots[g].degree = Degree::Group;
        n.fresh.push(g);
        n.local.push((name.into(), g));
        Ok(g)
    }

    /// The variables of a match of one of several operands: one that not
    /// every operand declares is a conditional singleton, or stays a group
    /// variable.
    ///
    /// # Errors
    ///
    /// 42000 for a group variable that another operand declares as a
    /// singleton.
    fn either(&mut self, operands: Vec<Decls>, n: &Names) -> Result<Decls, Error> {
        let mut out = Decls::new();
        for own in &operands {
            for (name, (kind, degree)) in own {
                let mut degree = *degree;
                for other in &operands {
                    degree = match (degree, other.get(name).map(|(_, d)| *d)) {
                        (Degree::Group, None | Some(Degree::Group)) => Degree::Group,
                        (Degree::Group, Some(_)) | (_, Some(Degree::Group)) => {
                            return Err(rule(&format!(
                                "'{name}' is a group variable in one operand of a union and \
                                 not in another"
                            )));
                        }
                        (Degree::Singleton, Some(Degree::Singleton)) => Degree::Singleton,
                        _ => Degree::Conditional,
                    };
                }
                if degree == Degree::Conditional
                    && let Some((_, s)) = n.local.iter().find(|(x, _)| x == name)
                {
                    self.slots[*s].degree = Degree::Conditional;
                }
                out.insert(name.clone(), (*kind, degree));
            }
        }
        Ok(out)
    }

    /// The second pass (module documentation): binds the conditions of `e`.
    ///
    /// # Errors
    ///
    /// Those of the conditions; 42000 for one that reads what it may not.
    pub(super) fn conditions<'a, I: Iterator<Item = Source<'a>>>(
        &mut self,
        e: &mut PathExpr,
        c: &mut Conditions<I>,
    ) -> Result<(), Error> {
        let lost = || crate::query::expr::internal("a path pattern without its text");
        match e {
            PathExpr::Node { slot, checks } => {
                let Some(Source::Element(f)) = c.sources.next() else {
                    return Err(lost());
                };
                if let Some(s) = *slot {
                    *checks = self.element_checks(s, VarKind::Node, f, c.start)?.0;
                    self.readable(checks, c, f.predicate.as_ref().map(|p| p.1))?;
                }
            }
            PathExpr::Edge {
                slot, ty, checks, ..
            } => {
                let Some(Source::Element(f)) = c.sources.next() else {
                    return Err(lost());
                };
                if let Some(s) = *slot {
                    (*checks, *ty) = self.element_checks(s, VarKind::Edge, f, c.start)?;
                    self.readable(checks, c, f.predicate.as_ref().map(|p| p.1))?;
                }
            }
            PathExpr::Concat(xs) => {
                for x in xs {
                    self.conditions(x, c)?;
                }
            }
            PathExpr::Union { branches, .. } => {
                for x in branches {
                    self.within(x, c)?;
                }
            }
            PathExpr::Optional(x) => self.within(x, c)?,
            PathExpr::Quant { body, .. } => {
                let Some(Source::Iteration(names)) = c.sources.next() else {
                    return Err(lost());
                };
                let depth = self.scope.len();
                self.scope.extend(names);
                let r = self.within(body, c);
                self.scope.truncate(depth);
                r?;
            }
            PathExpr::Group {
                mode, body, checks, ..
            } => {
                let strict = c.strict;
                c.strict |= mode.is_some_and(|m| m != PathMode::Walk);
                self.conditions(body, c)?;
                let Some(Source::Where(w)) = c.sources.next() else {
                    return Err(lost());
                };
                if let Some(w) = w {
                    let (x, reads) = self.at(w.1, |b| {
                        let r = b.element_value(Slot::MAX, c.start, w)?;
                        b.boolean(&r.0, "WHERE")?;
                        Ok(r)
                    })?;
                    *checks = split(x, &reads);
                    self.readable(checks, c, Some(w.1))?;
                }
                c.strict = strict;
            }
        }
        Ok(())
    }

    /// The second pass over a part that a match may not take, or takes
    /// several times: its own variables are bound where it is.
    fn within<'a, I: Iterator<Item = Source<'a>>>(
        &mut self,
        e: &mut PathExpr,
        c: &mut Conditions<I>,
    ) -> Result<(), Error> {
        let before = c.definite.clone();
        definite(e, &mut c.definite);
        let r = self.conditions(e, c);
        c.definite = before;
        r
    }

    /// Fails when one of `checks` reads what it may not (module
    /// documentation).
    fn readable<I>(
        &self,
        checks: &[Check],
        c: &Conditions<I>,
        span: Option<crate::query::span::Span>,
    ) -> Result<(), Error> {
        let own = checks.iter().flat_map(|c| &c.reads);
        for s in own.filter(|s| **s >= c.start) {
            let name = &self.slots[*s].name;
            let what = if *s == c.path {
                "the path variable of its own path pattern"
            } else if c.unbounded.contains(s) {
                "a variable over an unbounded quantifier in a selection over walks"
            } else if c.strict
                && self.slots[*s].degree == Degree::Conditional
                && !c.definite.contains(s)
            {
                "a variable that not every match binds, in a selective or restrictive path pattern"
            } else {
                continue;
            };
            return Err(self.locate(
                rule(&format!("a path pattern condition reads '{name}', {what}")),
                span.unwrap_or_default(),
            ));
        }
        Ok(())
    }
}

/// The conjuncts of `e`, each with the slots it reads; `reads` holds those
/// of the whole, its subqueries included.
pub(super) fn split(e: Expr, reads: &[Slot]) -> Vec<Check> {
    e.conjuncts()
        .into_iter()
        .map(|expr| {
            let mut own: BTreeSet<Slot> = expr.slots().into_iter().collect();
            if expr.has_subquery() {
                own.extend(reads);
            }
            Check {
                expr,
                reads: own.into_iter().collect(),
            }
        })
        .collect()
}

/// The variable `f` declares.
fn declared(f: &ast::ElementPatternFiller, kind: VarKind) -> Decls {
    f.variable
        .iter()
        .map(|Spanned(v, _)| (v.clone(), (kind, Degree::Singleton)))
        .collect()
}

/// Adds the variables of the next part of a concatenation to `all`.
///
/// # Errors
///
/// 42000 for one declared before that cannot be joined.
fn join(all: &mut Decls, next: Decls, different: bool) -> Result<(), Error> {
    for (name, (kind, degree)) in next {
        if let Some((_, before)) = all.get(&name) {
            let what = match (before, degree) {
                (Degree::Group, _) | (_, Degree::Group) => "group variable",
                (Degree::Conditional, _) | (_, Degree::Conditional) => "conditional singleton",
                _ if kind == VarKind::Value => "subpath variable",
                _ if kind == VarKind::Edge && different => {
                    return Err(super::pattern::twice(&name));
                }
                _ => continue,
            };
            return Err(rule(&format!("an implicit join on the {what} '{name}'")));
        }
        all.insert(name, (kind, degree));
    }
    Ok(())
}

//! Every match of a graph pattern, by brute force (rmp #594): walks are
//! taken edge by edge, and what a path pattern asks of them is tested when
//! they are complete. It shares no code with `src/query`.
//!
//! The rules are those of Deutsch et al., "Graph Pattern Matching in GQL and
//! SQL/PGQ" (SIGMOD 2022), sections 4 to 6, and the decisions of rmp #570 to
//! #574:
//!
//! * A path mode holds in its scope: the path, or a part in parentheses.
//!   `DIFFERENT EDGES` lets no edge be matched twice in the graph pattern.
//! * A condition is one of the match, or of the iteration that it is in. It
//!   reads every variable of the graph pattern, NULL for one that the match
//!   does not bind.
//! * Two matches of a path pattern are one when they have the same path, the
//!   same variables and operands of `|+|` at the same places of it, and the
//!   same value of each variable.
//! * A path search prefix then chooses among the matches with the same end
//!   nodes. The edges of the other path patterns, and the `WHERE` of the
//!   graph pattern, are looked at after the choice.
//! * A group variable is the list of the values that the iterations bind.

use std::collections::{BTreeMap, BTreeSet};

use super::ast::{Clause, Element, Expr, Label, Path, Quant, Query, Select, Step};
use super::eval::{Codes, Env, Reference, Row, has, taint, tainted};
use super::path::{Decls, Degree, Mode, Pat, Prefix, Rules, Way};
use super::value::{Eval, Fault, equal, neo4j, same};
use crate::types::Value;

/// A condition that waits for the end of the walk.
#[derive(Debug, Clone)]
struct Ask<'a> {
    what: What<'a>,
    /// The variables of the iterations that it is in.
    env: Env,
}

#[derive(Debug, Clone)]
enum What<'a> {
    Holds(&'a Expr),
    /// The property of the element is equal to the expression.
    Property(Value, &'a str, &'a Expr),
}

impl<'a> What<'a> {
    fn expr(&self) -> &'a Expr {
        match self {
            What::Holds(e) | What::Property(_, _, e) => e,
        }
    }
}

/// A walk and what it binds.
#[derive(Debug, Clone)]
struct Walk<'a> {
    elements: Vec<u64>,
    /// The variables of the innermost iteration, or of the path.
    env: Env,
    asks: Vec<Ask<'a>>,
    /// The names met, in order, each with the places in `elements` of what
    /// has it. With the walk they are the reduced path binding ("Graph
    /// Pattern Matching in GQL and SQL/PGQ", arXiv 2112.06217): a sequence
    /// of pairs of a variable and an element (6), in which adjacent node
    /// patterns give one element (6.3) and which does not say the iteration
    /// or the operand of a variable (6.5). The operand taken of a `|+|` is an
    /// entry too, `|+|` and its number, at the node where the alternation
    /// starts: "to avoid deduplication" (6.5) it must stay in the binding
    /// (derived; the paper has no example of its place; decision of rmp
    /// #572).
    names: Vec<(usize, usize, String)>,
}

impl Walk<'_> {
    fn end(&self) -> u64 {
        self.elements[self.elements.len() - 1]
    }

    fn edges(&self) -> usize {
        self.elements.len() / 2
    }

    /// The fuel of one more walk like this one. The fuel bounds the memory
    /// too, and what a walk holds is mostly its variables and conditions.
    fn cost(&self) -> usize {
        let asks = self.asks.iter().map(|a| 1 + a.env.len() / 4);
        1 + self.env.len() / 4 + self.names.len() / 8 + asks.sum::<usize>()
    }
}

/// Whether the walk `w` is one of the path mode `m`.
fn keeps(m: Mode, w: &[u64]) -> bool {
    let all_differ = |xs: &[u64]| xs.iter().collect::<BTreeSet<_>>().len() == xs.len();
    let edges: Vec<u64> = w.iter().skip(1).step_by(2).copied().collect();
    let nodes: Vec<u64> = w.iter().step_by(2).copied().collect();
    match m {
        Mode::Walk => true,
        Mode::Trail => all_differ(&edges),
        Mode::Acyclic => all_differ(&nodes),
        // Only the first and the last node may be one.
        Mode::Simple => {
            all_differ(&nodes) || all_differ(&nodes[1..]) && all_differ(&nodes[..nodes.len() - 1])
        }
    }
}

/// `p` as a path pattern expression.
fn expression(p: &Path) -> Pat {
    if let Some(rich) = &p.rich {
        return rich.1.full();
    }
    let mut parts = vec![Pat::Node(p.start.clone())];
    for s in &p.steps {
        let way = |d: super::ast::Dir| match d {
            super::ast::Dir::Right => Way::RIGHT,
            super::ast::Dir::Left => Way::LEFT,
            super::ast::Dir::Either => Way::EITHER,
            super::ast::Dir::Any => Way::ANY,
        };
        match s {
            Step::Edge(e, d, q, n) => {
                let edge = Pat::Edge(e.clone(), way(*d), false);
                parts.push(match q {
                    None => edge,
                    Some(q) => Pat::Quant(Box::new(edge), *q),
                });
                parts.push(Pat::Node(n.clone()));
            }
            Step::Group(first, hops, q, n) => {
                let mut inside = vec![Pat::Node(first.clone())];
                for (e, d, m) in hops {
                    inside.push(Pat::Edge(e.clone(), way(*d), false));
                    inside.push(Pat::Node(m.clone()));
                }
                parts.push(Pat::Quant(Box::new(Pat::Concat(inside)), *q));
                parts.push(Pat::Node(n.clone()));
            }
        }
    }
    Pat::Concat(parts)
}

/// Whether `v` may be read by `e`, subqueries included.
pub(super) fn reads(e: &Expr, vars: impl Fn(&str) -> bool) -> bool {
    let mut found = false;
    let mut look = |e: &Expr| match e {
        Expr::Var(v) => found |= vars(v),
        Expr::PathOf(vs) => found |= vs.iter().any(|v| vars(v)),
        // What its patterns join.
        Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) => {
            found |= super::eval::query_variables(q).iter().any(|v| vars(v));
        }
        _ => {}
    };
    e.walk(&mut look);
    found
}

/// The group variables of the path patterns.
pub(super) fn group_variables(paths: &[Path]) -> Vec<String> {
    let decls = paths.iter().filter_map(|p| expression(p).decls(true));
    (decls.flatten())
        .filter(|(_, (_, d))| matches!(d, Degree::Many(_)))
        .map(|(v, _)| v)
        .collect()
}

/// Whether no path pattern that chooses among paths shares a variable, but
/// those of its end nodes, with another path pattern or with what is `bound`
/// before: a selection is made before the join, so such a variable must not
/// say which paths it chooses among ("Graph Pattern Matching in GQL and
/// SQL/PGQ", arXiv 2112.06217, section 6.5; rmp #614).
pub(super) fn isolated(rules: &Rules, paths: &[Path], bound: impl Fn(&str) -> bool) -> bool {
    let pats: Vec<Pat> = paths.iter().map(expression).collect();
    let names = |i: usize| -> Vec<String> {
        let decls = pats[i].decls(true).unwrap_or_default();
        decls.into_keys().chain(paths[i].var.clone()).collect()
    };
    let all: Vec<Vec<String>> = (0..paths.len()).map(names).collect();
    (0..paths.len()).all(|i| {
        let ends = super::path_gen::ends(&pats[i]);
        !rules.prefix(&paths[i]).selective()
            || all[i].iter().filter(|v| !ends.contains(v)).all(|v| {
                let mut others = all.iter().enumerate().filter(|(j, _)| *j != i);
                !bound(v) && !others.any(|(_, names)| names.contains(v))
            })
    })
}

/// The order in which the path patterns are matched, `None` when there is
/// none: a selection is made among the paths that meet the conditions inside
/// its pattern, so what these read must be known before it. A path pattern
/// without a selection comes first and leaves them for the joined row
/// ("Graph Pattern Matching in GQL and SQL/PGQ", arXiv 2112.06217, sections
/// 5.2 and 6.5; rmp #627). The variables `bound` are known at the start.
pub(super) fn order(
    rules: &Rules,
    paths: &[Path],
    bound: impl Fn(&str) -> bool,
) -> Option<Vec<usize>> {
    let mut pats: Vec<Pat> = paths.iter().map(expression).collect();
    let declared: Vec<BTreeSet<String>> = (pats.iter().zip(paths))
        .map(|(pat, path)| {
            let decls = pat.decls(true).unwrap_or_default();
            decls.into_keys().chain(path.var.clone()).collect()
        })
        .collect();
    let selective = |i: &usize| rules.prefix(&paths[*i]).selective();
    let (mut left, mut out): (Vec<usize>, Vec<usize>) = (0..paths.len()).partition(selective);
    while !left.is_empty() {
        let ready = left.iter().position(|&i| {
            let unknown = |v: &str| {
                let known = |j: &usize| declared[*j].contains(v);
                !bound(v) && !known(&i) && !out.iter().any(known) && left.iter().any(known)
            };
            !pats[i].exprs_mut().iter().any(|e| reads(e, unknown))
        });
        out.push(left.remove(ready?));
    }
    Some(out)
}

/// Why GQL refuses the pattern of a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A selection shares an inner variable ([`isolated`]).
    Shares,
    /// Selections need each other ([`order`]).
    Circle,
}

/// What GQL refuses in the graph patterns of `q`: nothing in most statements.
pub(super) fn refusals(q: &Query) -> Vec<Refusal> {
    let mut out = Vec::new();
    refusals_after(q, &mut BTreeSet::new(), &mut out);
    out
}

/// [`refusals`] for `q` after the variables `bound`.
fn refusals_after(q: &Query, bound: &mut BTreeSet<String>, out: &mut Vec<Refusal>) {
    let mut outer = bound.clone();
    // The variables that every operand of a set operator starts with.
    let mut start = bound.clone();
    for c in &q.clauses {
        let before = bound.clone();
        match c {
            Clause::Match { rules, paths, .. } => {
                let mut new = super::eval::pattern_variables(paths);
                if let Some(only) = &rules.only {
                    new.retain(|v| only.contains(v));
                }
                bound.extend(new);
                if !isolated(rules, paths, |v| before.contains(v)) {
                    out.push(Refusal::Shares);
                }
                if order(rules, paths, |v| before.contains(v)).is_none() {
                    out.push(Refusal::Circle);
                }
            }
            Clause::Let(defs) => bound.extend(defs.iter().map(|(v, _)| v.clone())),
            Clause::For(v, _, count) => {
                bound.insert(v.clone());
                bound.extend(count.iter().map(|(_, n)| n.clone()));
            }
            // In scope in all parts of the statement.
            Clause::Define(defs) => {
                outer.extend(defs.iter().map(|(v, _)| v.clone()));
                bound.extend(outer.iter().cloned());
                start.clone_from(bound);
            }
            Clause::Call { scope, body, .. } => {
                let mut inner = before.clone();
                if let Some(scope) = scope {
                    inner.retain(|v| scope.contains(v));
                }
                refusals_after(body, &mut inner, out);
                bound.extend(columns(body));
            }
            Clause::Braces(body) => {
                refusals_after(body, &mut before.clone(), out);
                bound.clone_from(&outer);
                bound.extend(columns(body));
            }
            Clause::Block(body) => refusals_after(body, bound, out),
            Clause::Return(r) => {
                bound.clone_from(&outer);
                bound.extend(r.items.iter().map(|(_, v)| v.clone()));
            }
            Clause::Op(_) => bound.clone_from(&start),
            Clause::Next(names) => {
                if let Some(names) = names {
                    bound.clone_from(&outer);
                    bound.extend(names.iter().map(|(_, v)| v.clone()));
                }
                start.clone_from(bound);
            }
            _ => {}
        }
        // A result leaves only its columns, but its own expressions read what
        // was bound before it (rmp #655).
        let known: BTreeSet<String> = before.union(bound).cloned().collect();
        for e in c.clone().exprs_mut() {
            e.walk(&mut |e| {
                if let Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) = e {
                    refusals_after(q, &mut known.clone(), out);
                }
            });
        }
    }
}

/// The columns of the result of `q`.
fn columns(q: &Query) -> Vec<String> {
    let result = q.clauses.iter().rev().find_map(|c| match c {
        Clause::Return(r) => Some(r.items.iter().map(|(_, v)| v.clone()).collect()),
        Clause::Braces(body) => Some(columns(body)),
        _ => None,
    });
    result.unwrap_or_default()
}

/// The scopes of path modes that a walk is in, each with its first place.
type Scopes = Vec<(Mode, usize)>;

/// A path pattern of a graph pattern, in the form that is matched.
struct Part<'p> {
    path: &'p Path,
    pat: Pat,
    prefix: Prefix,
    decls: Decls,
}

/// A match of the path patterns so far.
struct Found<'a> {
    env: Env,
    used: BTreeSet<u64>,
    /// The conditions that read what is not bound yet.
    asks: Vec<Ask<'a>>,
    /// What tells the match of each path pattern from the others, equal for
    /// matches that are one.
    ids: Vec<String>,
}

/// The lengths up to which a walk without a bound is looked for.
const LENGTHS: [usize; 6] = [5, 8, 12, 16, 24, 32];

impl Reference {
    /// The matches of the graph pattern `paths` for the row `env`.
    pub(super) fn graph_pattern(
        &mut self,
        rules: &Rules,
        paths: &[Path],
        cond: Option<&Expr>,
        env: &Env,
    ) -> Eval<Vec<Row<Env>>> {
        if !isolated(rules, paths, |v| env.contains_key(v)) {
            return Err(Fault::Skip("a selection that shares an inner variable"));
        }
        let Some(order) = order(rules, paths, |v| env.contains_key(v)) else {
            return Err(Fault::Skip("selections that need each other"));
        };
        let mut parts = Vec::new();
        for path in paths {
            let pat = expression(path);
            let Some(decls) = pat.decls(rules.repeats()) else {
                return Err(Fault::Skip("a pattern with a wrong declaration"));
            };
            parts.push(Part {
                path,
                pat,
                prefix: rules.prefix(path),
                decls,
            });
        }
        let declares =
            |p: &Part<'_>, v: &str| p.decls.contains_key(v) || p.path.var.as_deref() == Some(v);
        let order: Vec<&Part<'_>> = order.into_iter().map(|i| &parts[i]).collect();
        let mut found = vec![Found {
            env: env.clone(),
            used: BTreeSet::new(),
            asks: Vec::new(),
            ids: Vec::new(),
        }];
        for (i, p) in order.iter().enumerate() {
            // What only a later path pattern binds. A condition that waited for
            // a name of its own pattern would be asked after the selection.
            let later = |v: &str| {
                !env.contains_key(v)
                    && !order[..=i].iter().any(|p| declares(p, v))
                    && order[i + 1..].iter().any(|p| declares(p, v))
            };
            let mut out = Vec::new();
            for f in found {
                for (mut one, walk) in self.path_pattern(p, rules, &f.env, &later)? {
                    let edges: Vec<u64> = walk.iter().skip(1).step_by(2).copied().collect();
                    if !rules.repeats() && edges.iter().any(|e| f.used.contains(e)) {
                        continue;
                    }
                    one.used = &f.used | &edges.into_iter().collect();
                    let (now, wait): (Vec<Ask<'_>>, Vec<Ask<'_>>) =
                        (f.asks.iter().cloned()).partition(|a| !reads(a.what.expr(), later));
                    one.asks.extend(wait);
                    one.ids.splice(0..0, f.ids.iter().cloned());
                    if self.asked(&mut one.env, &now)? {
                        out.push(one);
                    }
                }
            }
            found = out;
        }
        let mut out = Vec::new();
        let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
        for Found { env, ids, .. } in found {
            if !seen.insert(ids) {
                continue;
            }
            let mut codes = tainted(&env);
            if let Some(c) = cond {
                match self.row(&[c], &env, |me| me.holds(c, &env))? {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(more) => codes.extend(more),
                }
            }
            out.push(if codes.is_empty() {
                Ok(env)
            } else {
                Err(codes)
            });
        }
        Ok(out)
    }

    /// Whether the conditions hold for `env`, which is marked with the codes
    /// of those that fail.
    fn asked(&mut self, env: &mut Env, asks: &[Ask<'_>]) -> Eval<bool> {
        let mut codes = Codes::new();
        for a in asks {
            let mut all = env.clone();
            all.extend(a.env.clone());
            let e = a.what.expr();
            let is = self.row(&[e], &all, |me| match &a.what {
                What::Holds(e) => me.holds(e, &all),
                What::Property(v, k, e) => {
                    let want = me.expr(e, &all)?;
                    Ok(equal(&me.property(v, k)?, &want) == Some(true))
                }
            })?;
            match is {
                Ok(false) => return Ok(false),
                Ok(true) => {}
                Err(more) => codes.extend(more),
            }
        }
        if !codes.is_empty() {
            taint(env, &codes);
        }
        Ok(true)
    }

    /// The matches of the path pattern `p` that its prefix keeps, each with
    /// its path; `later`: the variables that later path patterns bind.
    fn path_pattern<'a>(
        &mut self,
        p: &'a Part<'_>,
        rules: &Rules,
        env: &Env,
        later: &dyn Fn(&str) -> bool,
    ) -> Eval<Vec<(Found<'a>, Vec<u64>)>> {
        let mut scopes = Scopes::new();
        scopes.extend(p.prefix.mode.map(|m| (m, 0)));
        if !rules.repeats() {
            scopes.push((Mode::Trail, 0));
        }
        let endless = rules.repeats() && p.prefix.walk() && p.pat.endless();
        if !endless {
            let all = self.walks(p, env, &scopes, usize::MAX, later)?;
            return Ok(self.selected(all, &p.prefix));
        }
        if !p.prefix.selective() {
            return Err(Fault::Skip("walks without a bound"));
        }
        // Of more than `min + nodes` iterations of a quantifier, two within
        // `nodes` of each other start at one node: without those between them
        // there is a match too. So a match longer than `long` has a shorter
        // one, by at most `cut` edges (no condition of a selective pattern
        // reads the whole list of the iterations: `Place::bounded`).
        let nodes = self.connected();
        let open = |q: &Quant| q.min + nodes;
        let long = p.pat.length(&open) as usize;
        let cut = (nodes * p.pat.iteration(&open)) as usize;
        for most in LENGTHS.into_iter().filter(|most| *most >= long) {
            let all = self.walks(p, env, &scopes, most, later)?;
            if decided(&all, &p.prefix, most.saturating_sub(cut)) {
                self.most = self.most.min(most);
                return Ok(self.selected(all, &p.prefix));
            }
        }
        Err(Fault::Skip("a selection over long walks"))
    }

    /// The most nodes that edges connect, in any direction.
    fn connected(&self) -> u32 {
        let mut part: BTreeMap<u64, u64> = self.graph.nodes.keys().map(|n| (*n, *n)).collect();
        for e in self.graph.edges.values() {
            let (a, b) = (part[&e.from], part[&e.to]);
            part.values_mut().filter(|p| **p == b).for_each(|p| *p = a);
        }
        let mut sizes: BTreeMap<u64, u32> = BTreeMap::new();
        for p in part.into_values() {
            *sizes.entry(p).or_default() += 1;
        }
        sizes.into_values().max().unwrap_or(0)
    }

    /// Every match of `p` of at most `most` edges whose conditions hold.
    fn walks<'a>(
        &mut self,
        p: &'a Part<'_>,
        env: &Env,
        scopes: &Scopes,
        most: usize,
        later: &dyn Fn(&str) -> bool,
    ) -> Eval<Vec<(Found<'a>, Vec<u64>)>> {
        let mut all = Vec::new();
        for id in self.graph.nodes.keys().copied().collect::<Vec<_>>() {
            let walk = Walk {
                elements: vec![id],
                env: Env::new(),
                asks: Vec::new(),
                names: Vec::new(),
            };
            all.extend(self.take(&p.pat, walk, scopes, most, env)?);
        }
        let mut out: Vec<(Found<'a>, Vec<u64>)> = Vec::new();
        // One of each set of equal matches: a reduced path binding is kept
        // once, whatever the ways to match it (6.5). Neo4j keeps each way.
        let merges = !neo4j();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for mut w in all {
            self.burn_by(w.cost() + p.decls.len() / 4)?;
            for v in p.decls.keys() {
                w.env.entry(v.clone()).or_insert(Value::Null);
            }
            let names = std::mem::take(&mut w.names);
            let mut all = env.clone();
            all.extend(w.env);
            if let Some(v) = &p.path.var {
                all.insert(v.clone(), Value::Path(w.elements.clone().into()));
            }
            let (wait, now): (Vec<Ask<'a>>, Vec<Ask<'a>>) =
                (w.asks.into_iter()).partition(|a| reads(a.what.expr(), later));
            if self.asked(&mut all, &now)? {
                // Equal matches are merged once their conditions have held:
                // those that wait, at the end of the graph pattern.
                let id = match merges {
                    true => format!("{:?}", (&w.elements, &names, &all)),
                    false => out.len().to_string(),
                };
                if merges && wait.is_empty() && !seen.insert(id.clone()) {
                    continue;
                }
                let found = Found {
                    env: all,
                    used: BTreeSet::new(),
                    asks: wait,
                    ids: vec![id],
                };
                out.push((found, w.elements));
            }
        }
        Ok(out)
    }

    /// The walks that `prefix` keeps of each pair of end nodes.
    fn selected<'a>(
        &mut self,
        walks: Vec<(Found<'a>, Vec<u64>)>,
        prefix: &Prefix,
    ) -> Vec<(Found<'a>, Vec<u64>)> {
        let Some(s) = prefix.select.filter(|_| prefix.selective()) else {
            return walks;
        };
        let mut out = Vec::new();
        for mut group in by_ends(walks).into_values() {
            group.sort_by_key(|(_, w)| w.len());
            let lengths: Vec<usize> = group.iter().map(|(_, w)| w.len()).collect();
            let distinct: BTreeSet<usize> = lengths.iter().copied().collect();
            let up_to = |k: u32| {
                let last = distinct.iter().nth(k as usize - 1).or(distinct.last());
                lengths.iter().filter(|n| Some(*n) <= last).count()
            };
            let keep = match s {
                Select::All => group.len(),
                Select::Any(k) | Select::Shortest(k) => k as usize,
                Select::AnyShortest => 1,
                Select::AllShortest => up_to(1),
                Select::Groups(k) => up_to(k),
            };
            if keep < group.len() {
                let tie = matches!(s, Select::Any(_)) || lengths[keep - 1] == lengths[keep];
                self.open |= tie;
                if !(tie && self.unselected) {
                    group.truncate(keep);
                }
            }
            out.extend(group);
        }
        out
    }

    /// Every way in which `p` goes on from the end of `walk`.
    fn take<'a>(
        &mut self,
        p: &'a Pat,
        mut walk: Walk<'a>,
        scopes: &Scopes,
        most: usize,
        outer: &Env,
    ) -> Eval<Vec<Walk<'a>>> {
        self.burn_by(walk.cost())?;
        Ok(match p {
            Pat::Node(e) => {
                let labels = self.graph.nodes[&walk.end()].labels.clone();
                let is = e.label.as_ref().is_none_or(|l| has(l, &labels));
                let v = Value::Node(walk.end());
                (is && meet(e, v, &mut walk, outer))
                    .then_some(walk)
                    .into_iter()
                    .collect()
            }
            Pat::Edge(e, way, _) => {
                let mut out = Vec::new();
                if walk.edges() >= most {
                    return Ok(out);
                }
                let at = walk.end();
                for (id, edge) in self.graph.edges.clone() {
                    let (from, to) = (edge.from == at, edge.to == at);
                    let other = if edge.directed {
                        // A self-loop is one match in every direction.
                        match (way.right && from, way.left && to) {
                            (true, _) => edge.to,
                            (false, true) => edge.from,
                            _ => continue,
                        }
                    } else if way.none && from {
                        edge.to
                    } else if way.none && to {
                        edge.from
                    } else {
                        continue;
                    };
                    if !type_is(e.label.as_ref(), &edge.label) {
                        continue;
                    }
                    self.burn_by(walk.cost())?;
                    let mut walk = walk.clone();
                    walk.elements.extend([id, other]);
                    if scopes
                        .iter()
                        .all(|(m, at)| keeps(*m, &walk.elements[*at..]))
                        && meet(e, Value::Edge(id), &mut walk, outer)
                    {
                        out.push(walk);
                    }
                }
                out
            }
            Pat::Concat(xs) => {
                let mut found = vec![walk];
                for x in xs {
                    let mut out = Vec::new();
                    for w in found {
                        out.extend(self.take(x, w, scopes, most, outer)?);
                    }
                    found = out;
                }
                found
            }
            Pat::Union(multiset, xs) => {
                let mut out = Vec::new();
                for (i, x) in xs.iter().enumerate() {
                    let mut walk = walk.clone();
                    if *multiset {
                        // Two for each edge before it, whether or not the
                        // node is already met.
                        let at = walk.elements.len() / 2 * 2;
                        walk.names
                            .push((at, at, format!("|+| {:?} {i}", xs.as_ptr())));
                    }
                    out.extend(self.take(x, walk, scopes, most, outer)?);
                }
                out
            }
            Pat::Opt(x) => {
                let mut out = vec![walk.clone()];
                out.extend(self.take(x, walk, scopes, most, outer)?);
                out
            }
            Pat::Group {
                mode,
                body,
                var,
                cond,
            } => {
                let start = walk.elements.len() - 1;
                let mut scopes = scopes.clone();
                scopes.extend(mode.map(|m| (m, start)));
                let mut out = self.take(body, walk, &scopes, most, outer)?;
                for w in &mut out {
                    if let Some(v) = var {
                        w.names.push((start, w.elements.len() - 1, v.clone()));
                        let part = w.elements[start..].to_vec();
                        w.env.insert(v.clone(), Value::Path(part.into()));
                    }
                    w.asks.extend(cond.iter().map(|c| Ask {
                        what: What::Holds(c),
                        env: Env::new(),
                    }));
                }
                out
            }
            Pat::Quant(x, q) => {
                if x.shortest() == 0 {
                    return Err(Fault::Skip("an iteration without an edge"));
                }
                let vars: Vec<(String, Degree)> = match x.decls(true) {
                    Some(d) => d.into_iter().map(|(v, (_, d))| (v, d)).collect(),
                    None => return Err(Fault::Skip("a pattern with a wrong declaration")),
                };
                let mut out = Vec::new();
                let empty: BTreeMap<String, Vec<Value>> =
                    vars.iter().map(|(v, _)| (v.clone(), vec![])).collect();
                let mut level = vec![(walk, empty)];
                let mut count = 0;
                while !level.is_empty() {
                    if count >= q.min {
                        for (walk, lists) in &level {
                            self.burn_by(walk.cost() + 2 * lists.len())?;
                            let mut walk = walk.clone();
                            for (v, l) in lists {
                                walk.env.insert(v.clone(), Value::List(l.clone().into()));
                            }
                            out.push(walk);
                        }
                    }
                    if q.max == Some(count) {
                        break;
                    }
                    let mut next = Vec::new();
                    for (walk, lists) in level {
                        let inside = Walk {
                            env: Env::new(),
                            asks: Vec::new(),
                            ..walk.clone()
                        };
                        // No variable of an iteration is bound outside.
                        for w in self.take(x, inside, scopes, most, &Env::new())? {
                            let mut own = w.env;
                            let mut lists = lists.clone();
                            for (v, _) in &vars {
                                let value = own.entry(v.clone()).or_insert(Value::Null);
                                if *value != Value::Null
                                    && let Some(l) = lists.get_mut(v)
                                {
                                    l.push(value.clone());
                                }
                            }
                            let mut asks = walk.asks.clone();
                            asks.extend(w.asks.into_iter().map(|mut a| {
                                for (v, x) in &own {
                                    a.env.entry(v.clone()).or_insert_with(|| x.clone());
                                }
                                a
                            }));
                            let walk = Walk {
                                elements: w.elements,
                                env: walk.env.clone(),
                                asks,
                                names: w.names,
                            };
                            self.burn_by(walk.cost() + 2 * lists.len())?;
                            next.push((walk, lists));
                        }
                    }
                    level = next;
                    count += 1;
                }
                out
            }
            Pat::Simplified(..) => return Err(Fault::Skip("a pattern that is not full")),
        })
    }
}

type Selected<'a> = Vec<(Found<'a>, Vec<u64>)>;

fn by_ends(walks: Selected<'_>) -> BTreeMap<(u64, u64), Selected<'_>> {
    let mut out: BTreeMap<(u64, u64), Selected<'_>> = BTreeMap::new();
    for w in walks {
        let ends = (w.1[0], w.1[w.1.len() - 1]);
        out.entry(ends).or_default().push(w);
    }
    out
}

/// Whether the walks found say what `prefix` keeps of all walks: each pair of
/// end nodes has as many as it keeps, or none longer than `short`, and then
/// none that is longer than those looked for.
fn decided(walks: &[(Found<'_>, Vec<u64>)], prefix: &Prefix, short: usize) -> bool {
    let mut ends: BTreeMap<(u64, u64), Vec<usize>> = BTreeMap::new();
    for (_, w) in walks {
        let of = (w[0], w[w.len() - 1]);
        ends.entry(of).or_default().push(w.len() / 2);
    }
    ends.values().all(|lengths| {
        let distinct: BTreeSet<usize> = lengths.iter().copied().collect();
        let enough = match prefix.select {
            None | Some(Select::All) => false,
            Some(Select::Any(k) | Select::Shortest(k)) => lengths.len() >= k as usize,
            Some(Select::AnyShortest | Select::AllShortest) => true,
            Some(Select::Groups(k)) => distinct.len() >= k as usize,
        };
        enough || distinct.last().is_none_or(|n| *n <= short)
    })
}

fn type_is(l: Option<&Label>, ty: &str) -> bool {
    l.is_none_or(|l| has(l, &BTreeSet::from([ty.to_owned()])))
}

/// Binds the variable of `e` to `v` and notes the conditions of `e`, unless
/// the variable is another element.
fn meet<'a>(e: &'a Element, v: Value, walk: &mut Walk<'a>, outer: &Env) -> bool {
    if let Some(name) = &e.var {
        let bound = walk.env.get(name).or_else(|| outer.get(name));
        if bound.is_some_and(|b| !same(b, &v)) {
            return false;
        }
        walk.env.insert(name.clone(), v.clone());
        let last = walk.elements.len() - 1;
        let at = last - usize::from(matches!(v, Value::Edge(_)));
        walk.names.push((at, at, name.clone()));
    }
    let ask = |what| Ask {
        what,
        env: Env::new(),
    };
    walk.asks
        .extend((e.props.iter()).map(|(k, x)| ask(What::Property(v.clone(), k, x))));
    // The grammar has one or the other.
    if e.props.is_empty() {
        walk.asks.extend(e.cond.iter().map(|c| ask(What::Holds(c))));
    }
    true
}

//! A generator of graph patterns that draws every form of the grammar (rmp
//! #594): the shape first, with a variable of its own for each element, then
//! equalities between them, then conditions over what each place can read.

use std::collections::BTreeSet;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::ast::{
    Agg, Clause, Cmp, Dir, Element, Expr, Fun, Label, Page, Path, Quant, Query, Return, Select,
    Step,
};
use super::eval::{Edge, Graph, Node};
use super::r#gen::{LABELS, Statement, TYPES, Ty};
use super::path::{Decls, Degree, Kind, Mode, Pat, Prefix, Rules, Short, Way};
use super::path_eval::isolated;
use crate::types::Value;

fn pick<'a, T>(rng: &mut ChaCha8Rng, xs: &'a [T]) -> &'a T {
    &xs[rng.random_range(0..xs.len())]
}

/// A graph of few elements, so that all walks of every pattern can be taken,
/// with self-loops, parallel edges and undirected ones.
pub(crate) fn small_graph(rng: &mut ChaCha8Rng) -> Graph {
    let mut g = Graph::default();
    let props = |rng: &mut ChaCha8Rng, uid: u64| {
        let mut p = vec![("uid".to_owned(), Value::Int(uid as i64))];
        for k in ["i", "w"] {
            if rng.random_range(0..100) < 85 {
                p.push((k.to_owned(), Value::Int(rng.random_range(-1..3))));
            }
        }
        p.into_iter().collect()
    };
    let nodes = rng.random_range(1..=5);
    for id in 0..nodes {
        let labels: BTreeSet<String> = (LABELS[..2].iter())
            .filter(|_| rng.random_range(0..100) < 50)
            .map(|l| (*l).to_owned())
            .collect();
        let props = props(rng, id);
        g.nodes.insert(id, Node { labels, props });
    }
    for i in 0..rng.random_range(0..=7) {
        let from = rng.random_range(0..nodes);
        let id = 100 + i;
        let edge = Edge {
            label: (*pick(rng, &TYPES)).to_owned(),
            from,
            to: if rng.random_range(0..100) < 12 {
                from
            } else {
                rng.random_range(0..nodes)
            },
            directed: rng.random_range(0..100) < 75,
            props: props(rng, id),
        };
        g.edges.insert(id, edge);
    }
    g
}

/// A graph pattern, and the variables that it adds to the scope.
pub(crate) struct Drawn {
    pub(crate) rules: Rules,
    pub(crate) paths: Vec<Path>,
    pub(crate) cond: Option<Expr>,
    pub(crate) scope: Vec<(String, Ty)>,
}

/// What a condition can read where it stands.
#[derive(Clone)]
struct Place {
    visible: Decls,
    /// The variables that every match binds here.
    definite: BTreeSet<String>,
    /// Whether the condition may read only those.
    strict: bool,
    /// Whether no list or path without a bound may be read.
    bounded: bool,
}

/// The generator: `names` numbers the variables.
struct Draw<'a> {
    rng: &'a mut ChaCha8Rng,
    names: &'a mut u32,
    /// Whether a selection may share a variable between its end nodes, which
    /// GQL refuses.
    shared: bool,
}

/// A graph pattern in which the nodes `bound` may stand.
pub(crate) fn draw(rng: &mut ChaCha8Rng, names: &mut u32, bound: &[String]) -> Drawn {
    let mut d = Draw {
        rng,
        names,
        shared: false,
    };
    loop {
        if let Some(out) = d.pattern(bound) {
            return out;
        }
    }
}

/// `MATCH …` with every form, and all of its variables.
pub(crate) fn statement(rng: &mut ChaCha8Rng) -> Statement {
    let mut names = 0;
    let (before, mut drawn) = if rng.random_range(0..100) < 4 {
        refused(rng, &mut names)
    } else {
        (None, draw(rng, &mut names, &[]))
    };
    let mut items = Vec::new();
    let mut add = |v: &str| {
        let alias = format!("c{}", items.len());
        items.push((Expr::Var(v.to_owned()), alias));
    };
    for (i, p) in drawn.paths.iter_mut().enumerate() {
        add(p.var.get_or_insert_with(|| format!("r{i}")));
    }
    let own: BTreeSet<String> = super::eval::pattern_variables(&drawn.paths)
        .into_iter()
        .collect();
    for v in &own {
        if !drawn.paths.iter().any(|p| p.var.as_ref() == Some(v)) {
            add(v);
        }
    }
    let mut clauses: Vec<Clause> = before.into_iter().collect();
    clauses.push(Clause::Match {
        optional: rng.random_range(0..100) < 8,
        rules: drawn.rules,
        paths: drawn.paths,
        cond: drawn.cond,
    });
    clauses.push(Clause::Return(Return {
        distinct: false,
        items,
        group: None,
        having: None,
        select: false,
        page: Page::default(),
    }));
    Statement {
        query: Query { clauses },
        risky: false,
    }
}

/// A graph pattern with a selection that shares a variable between its end
/// nodes (rmp #614), with the earlier clause that binds it when there is one.
fn refused(rng: &mut ChaCha8Rng, names: &mut u32) -> (Option<Clause>, Drawn) {
    let before = rng.random_range(0..2) == 0;
    let bound: Vec<String> = before.then(|| "n0".to_owned()).into_iter().collect();
    let drawn = loop {
        let mut d = Draw {
            rng,
            names,
            shared: true,
        };
        if let Some(out) = d.pattern(&bound)
            && !isolated(&out.rules, &out.paths, |v| bound.iter().any(|b| b == v))
        {
            break out;
        }
    };
    let clause = before.then(|| Clause::Match {
        optional: false,
        rules: Rules::default(),
        paths: vec![Path {
            start: Element {
                var: Some("n0".to_owned()),
                ..Element::default()
            },
            ..Path::default()
        }],
        cond: None,
    });
    (clause, drawn)
}

impl Draw<'_> {
    fn chance(&mut self, p: u32) -> bool {
        self.rng.random_range(0..100) < p
    }

    fn fresh(&mut self, prefix: &str) -> String {
        *self.names += 1;
        format!("{prefix}{}", self.names)
    }

    fn mode(&mut self) -> Mode {
        *pick(
            self.rng,
            &[Mode::Walk, Mode::Trail, Mode::Simple, Mode::Acyclic],
        )
    }

    fn prefix(&mut self) -> Prefix {
        const SELECTS: [Select; 9] = [
            Select::All,
            Select::Any(1),
            Select::Any(2),
            Select::AnyShortest,
            Select::AllShortest,
            Select::Shortest(1),
            Select::Shortest(2),
            Select::Groups(1),
            Select::Groups(2),
        ];
        let select = self.chance(65).then(|| *pick(self.rng, &SELECTS));
        let mode = (select.is_none() || self.chance(50)).then(|| self.mode());
        let noun = self.chance(20).then(|| self.rng.random());
        Prefix { select, mode, noun }
    }

    fn label(&mut self, names: &[&str]) -> Label {
        let one = |rng: &mut ChaCha8Rng| Box::new(Label::Is((*pick(rng, names)).to_owned()));
        match self.rng.random_range(0..12) {
            10 => Label::Any,
            11 => Label::Not(Box::new(Label::Any)),
            0 => Label::Not(one(self.rng)),
            1 => Label::Or(one(self.rng), one(self.rng)),
            2 => Label::And(one(self.rng), one(self.rng)),
            _ => *one(self.rng),
        }
    }

    fn element(&mut self, prefix: &str) -> Element {
        let labels: &[&str] = if prefix == "n" { &LABELS[..2] } else { &TYPES };
        Element {
            var: self.chance(60).then(|| self.fresh(prefix)),
            label: self.chance(25).then(|| self.label(labels)),
            ..Element::default()
        }
    }

    fn way(&mut self) -> Way {
        if self.chance(45) {
            Way::RIGHT
        } else {
            *pick(self.rng, &Way::ALL)
        }
    }

    fn edge(&mut self) -> Pat {
        if self.chance(15) {
            return Pat::Edge(Element::default(), self.way(), true);
        }
        Pat::Edge(self.element("e"), self.way(), false)
    }

    fn quant(&mut self) -> Quant {
        let (min, max) = *pick(
            self.rng,
            &[
                (0, Some(1)),
                (0, Some(2)),
                (1, Some(2)),
                (2, Some(2)),
                (1, Some(3)),
                (0, None),
                (1, None),
                (2, None),
            ],
        );
        Quant { min, max }
    }

    fn group(&mut self, depth: u32) -> Pat {
        Pat::Group {
            var: self.chance(35).then(|| self.fresh("q")),
            mode: self.chance(35).then(|| self.mode()),
            body: Box::new(self.sequence(depth)),
            cond: None,
        }
    }

    fn short(&mut self, depth: u32) -> Short {
        let form = if depth == 0 {
            0
        } else {
            self.rng.random_range(0..10)
        };
        let sub = |me: &mut Self| me.short(depth - 1);
        match form {
            0..=3 => loop {
                // The simplified syntax has no wildcard.
                match self.label(&TYPES) {
                    Label::Any => {}
                    Label::Not(x) if *x == Label::Any => {}
                    l => break Short::Label(l),
                }
            },
            4 => Short::Concat(vec![sub(self), sub(self)]),
            5 | 6 => {
                let xs = vec![sub(self), sub(self)];
                Short::Union(self.rng.random(), xs)
            }
            7 => {
                let x = Box::new(sub(self));
                Short::Quant(x, self.quant())
            }
            8 => Short::Opt(Box::new(sub(self))),
            _ => Short::Turned(self.way(), Box::new(sub(self))),
        }
    }

    /// A part of a path pattern that takes edges.
    fn step(&mut self, depth: u32) -> Pat {
        let form = self.rng.random_range(0..100);
        match form {
            _ if depth == 0 && form < 80 => self.edge(),
            0..45 => self.edge(),
            45..56 => {
                let e = self.edge();
                Pat::Quant(Box::new(e), self.quant())
            }
            56..68 if depth > 0 => {
                let x = self.group(depth - 1);
                Pat::Quant(Box::new(x), self.quant())
            }
            68..75 if depth > 0 => {
                let x = if self.chance(50) {
                    self.edge()
                } else {
                    self.group(depth - 1)
                };
                Pat::Opt(Box::new(x))
            }
            75..84 if depth > 0 => {
                let n = self.rng.random_range(2..4);
                let xs = (0..n).map(|_| self.sequence(depth - 1)).collect();
                Pat::Union(self.chance(40), xs)
            }
            84..92 if depth > 0 => self.group(depth - 1),
            _ => Pat::Simplified(self.way(), self.short(2)),
        }
    }

    fn sequence(&mut self, depth: u32) -> Pat {
        let steps = *pick(self.rng, &[0, 1, 1, 1, 1, 2, 2]);
        let mut out = Vec::new();
        for i in 0..=steps {
            if steps == 0 || self.chance(80) {
                out.push(Pat::Node(self.element("n")));
            }
            if self.chance(5) {
                out.push(Pat::Node(self.element("n")));
            }
            if i < steps {
                out.push(self.step(depth));
            }
        }
        if out.len() == 1 {
            return out.remove(0);
        }
        Pat::Concat(out)
    }

    /// A graph pattern, `None` when what was drawn breaks a rule.
    fn pattern(&mut self, bound: &[String]) -> Option<Drawn> {
        let repeatable = match self.rng.random_range(0..100) {
            // DIFFERENT EDGES hides an error of a path mode.
            0..55 => Some(true),
            55..62 => Some(false),
            _ => None,
        };
        let keep = self.chance(12).then(|| self.prefix());
        let rules = Rules {
            repeatable,
            keep,
            only: None,
        };
        let mut paths = Vec::new();
        for _ in 0..if self.chance(80) { 1 } else { 2 } {
            let prefix = if rules.keep.is_none() && self.chance(65) {
                self.prefix()
            } else {
                Prefix::default()
            };
            let pat = self.sequence(2);
            paths.push(Path {
                var: self.chance(40).then(|| self.fresh("p")),
                rich: Some(Box::new((prefix, pat))),
                ..Path::default()
            });
        }
        if !right(&rules, &paths, bound) {
            return None;
        }
        // Equalities, and one name in several operands of a union.
        for _ in 0..*pick(self.rng, &[0, 0, 1, 1, 2]) {
            let mut names: Vec<String> = super::eval::pattern_variables(&paths);
            if names.is_empty() {
                break;
            }
            let from = pick(self.rng, &names).clone();
            names.extend(bound.iter().cloned());
            let kind = |v: &String| {
                if bound.contains(v) {
                    Some('n')
                } else {
                    v.chars().next()
                }
            };
            names.retain(|v| kind(v) == kind(&from) && *v != from);
            if names.is_empty() {
                continue;
            }
            let to = pick(self.rng, &names).clone();
            let mut renamed = paths.clone();
            for p in &mut renamed {
                rename(&mut p.rich.as_mut()?.1, &from, &to);
                if p.var.as_ref() == Some(&from) {
                    p.var = Some(to.clone());
                }
            }
            let apart = || isolated(&rules, &renamed, |v| bound.iter().any(|b| b == v));
            if right(&rules, &renamed, bound) && (self.shared || apart()) {
                paths = renamed;
            }
        }
        // Conditions.
        let decls = |p: &Path| p.rich.as_ref().and_then(|r| r.1.decls(rules.repeats()));
        let mut all = Decls::new();
        let mut definite = BTreeSet::new();
        // A condition may also read a path pattern that is written later.
        if paths.len() > 1 && self.chance(30) {
            for path in &paths {
                all.extend(decls(path)?);
                all.extend((path.var.iter()).map(|v| (v.clone(), (Kind::Path, Degree::One))));
                definite.extend(path.rich.as_ref()?.1.definite());
                definite.extend(path.var.clone());
            }
        }
        for path in &mut paths {
            let prefix = rules.prefix(path);
            let own = decls(path)?;
            let mut place = Place {
                visible: all.clone(),
                definite: &definite | &path.rich.as_ref()?.1.definite(),
                strict: prefix.selective() || !prefix.walk(),
                bounded: prefix.selective() && rules.repeats() && prefix.walk(),
            };
            place.visible.extend(own.clone());
            // No condition reads the path variable of its own path pattern.
            if let Some(v) = &path.var {
                place.visible.remove(v);
                place.definite.remove(v);
            }
            self.conditions(&mut path.rich.as_mut()?.1, &place);
            definite.extend(place.definite);
            all.extend(own);
            if let Some(v) = &path.var {
                all.insert(v.clone(), (Kind::Path, Degree::One));
                definite.insert(v.clone());
            }
        }
        let place = Place {
            visible: all.clone(),
            definite,
            strict: false,
            bounded: false,
        };
        let cond = if self.chance(35) {
            self.condition(&place, None)
        } else {
            None
        };
        let list = |ty| Ty::List(Box::new(ty));
        let scope = (all.into_iter())
            .filter_map(|(v, (kind, degree))| {
                let ty = match (kind, degree) {
                    (Kind::Node, Degree::Many(1)) => list(Ty::Node),
                    (Kind::Edge, Degree::Many(1)) => list(Ty::Edge),
                    (_, Degree::Many(_)) => return None,
                    (Kind::Node, _) => Ty::Node,
                    (Kind::Edge, _) => Ty::Edge,
                    (Kind::Path, _) => Ty::Path,
                };
                Some((v, ty))
            })
            .collect();
        Some(Drawn {
            rules,
            paths,
            cond,
            scope,
        })
    }

    /// Puts conditions in some elements and parentheses of `p`.
    fn conditions(&mut self, p: &mut Pat, place: &Place) {
        match p {
            Pat::Node(e) | Pat::Edge(e, ..) => {
                let Some(v) = e.var.clone() else {
                    return;
                };
                if self.chance(8) {
                    let x = self.integer();
                    e.props.push(("i".to_owned(), x));
                } else if self.chance(18) {
                    e.cond = self.condition(place, Some(&v));
                }
            }
            Pat::Simplified(..) => {}
            Pat::Concat(xs) => xs.iter_mut().for_each(|x| self.conditions(x, place)),
            Pat::Union(..) | Pat::Opt(_) | Pat::Quant(..) => {
                let quantified = matches!(p, Pat::Quant(..));
                for x in p.parts_mut() {
                    let mut inside = place.clone();
                    if quantified {
                        // The iteration's own, not the lists of the same names.
                        let own = x.decls(true).unwrap_or_default();
                        inside.definite.retain(|v| !own.contains_key(v));
                        inside.visible.extend(own);
                    }
                    inside.definite.extend(x.definite());
                    self.conditions(x, &inside);
                }
            }
            Pat::Group {
                mode, body, cond, ..
            } => {
                let mut inside = place.clone();
                inside.strict |= mode.is_some_and(|m| m != Mode::Walk);
                self.conditions(body, &inside);
                if self.chance(35) {
                    *cond = self.condition(&inside, None);
                }
            }
        }
    }

    fn integer(&mut self) -> Expr {
        Expr::Lit(Value::Int(self.rng.random_range(-1..3)), self.chance(10))
    }

    fn cmp(&mut self) -> Cmp {
        *pick(
            self.rng,
            &[Cmp::Eq, Cmp::Ne, Cmp::Lt, Cmp::Le, Cmp::Gt, Cmp::Ge],
        )
    }

    /// A condition over the variables that `place` can read; `own`: the
    /// variable of the element that it is in.
    fn condition(&mut self, place: &Place, own: Option<&str>) -> Option<Expr> {
        let a = self.test(place, own)?;
        if self.chance(75) {
            return Some(a);
        }
        let b = self.test(place, own)?;
        let (a, b) = (Box::new(a), Box::new(b));
        Some(match self.rng.random_range(0..4) {
            0 | 1 => Expr::And(a, b),
            2 => Expr::Or(a, b),
            _ => Expr::Not(a),
        })
    }

    fn test(&mut self, place: &Place, own: Option<&str>) -> Option<Expr> {
        let usable: Vec<(String, (Kind, Degree))> = (place.visible.iter())
            .filter(|(v, (kind, degree))| {
                let bound =
                    !place.strict || *degree != Degree::Maybe || place.definite.contains(*v);
                let short = *kind != Kind::Path && !matches!(degree, Degree::Many(_));
                bound && (short || !place.bounded)
            })
            .map(|(v, d)| (v.clone(), *d))
            .collect();
        let var = |v: &str| Expr::Var(v.to_owned());
        let (v, (kind, degree)) = match own {
            Some(v) if self.chance(75) => usable.iter().find(|(x, _)| x == v)?.clone(),
            _ if usable.is_empty() => return None,
            _ => pick(self.rng, &usable).clone(),
        };
        let x = match (kind, degree) {
            (Kind::Path, Degree::Many(_)) => Expr::Call(Fun::Size, vec![var(&v)]),
            (Kind::Path, _) => Expr::Call(Fun::PathLength, vec![var(&v)]),
            (_, Degree::Many(_)) => {
                let x = if self.chance(50) {
                    Expr::Call(Fun::Size, vec![var(&v)])
                } else {
                    let kind = *pick(self.rng, &[Agg::Sum, Agg::Count, Agg::Min, Agg::Max]);
                    let k = *pick(self.rng, &["i", "w", "uid"]);
                    let x = Expr::Prop(Box::new(var(&v)), k.to_owned());
                    Expr::Fold(kind, self.chance(20), vec![v.clone()], Box::new(x))
                };
                let to = Expr::Lit(Value::Int(self.rng.random_range(0..4)), false);
                return Some(Expr::Cmp(self.cmp(), Box::new(x), Box::new(to)));
            }
            _ => {
                if self.chance(8) {
                    return Some(Expr::IsNull(Box::new(var(&v)), self.rng.random()));
                }
                let same: Vec<&(String, (Kind, Degree))> = usable
                    .iter()
                    .filter(|(x, (k, d))| *k == kind && *x != v && !matches!(d, Degree::Many(_)))
                    .collect();
                if !same.is_empty() && self.chance(20) {
                    let op = if self.rng.random() { Cmp::Eq } else { Cmp::Ne };
                    let other = var(&pick(self.rng, &same).0);
                    return Some(Expr::Cmp(op, Box::new(var(&v)), Box::new(other)));
                }
                if kind == Kind::Node && self.chance(6) {
                    return Some(self.neighbour(&v));
                }
                let k = *pick(self.rng, &["i", "w"]);
                Expr::Prop(Box::new(var(&v)), k.to_owned())
            }
        };
        let elements: Vec<&(String, (Kind, Degree))> = usable
            .iter()
            .filter(|(_, (k, d))| *k != Kind::Path && !matches!(d, Degree::Many(_)))
            .collect();
        let y = if !elements.is_empty() && self.chance(55) {
            let other = var(&pick(self.rng, &elements).0);
            Expr::Prop(Box::new(other), (*pick(self.rng, &["i", "w"])).to_owned())
        } else {
            self.integer()
        };
        Some(Expr::Cmp(self.cmp(), Box::new(x), Box::new(y)))
    }

    /// Whether the node `v` has an edge.
    fn neighbour(&mut self, v: &str) -> Expr {
        let start = Element {
            var: Some(v.to_owned()),
            ..Element::default()
        };
        let edge = Element {
            label: self.chance(50).then(|| self.label(&TYPES)),
            ..Element::default()
        };
        let dir = *pick(self.rng, &[Dir::Right, Dir::Left, Dir::Any]);
        Expr::Exists(Box::new(Query {
            clauses: vec![Clause::Match {
                optional: false,
                rules: Rules::default(),
                paths: vec![Path {
                    start,
                    steps: vec![Step::Edge(edge, dir, None, Element::default())],
                    ..Path::default()
                }],
                cond: None,
            }],
        }))
    }
}

fn rename(p: &mut Pat, from: &str, to: &str) {
    match p {
        Pat::Node(Element { var, .. })
        | Pat::Edge(Element { var, .. }, ..)
        | Pat::Group { var, .. }
            if var.as_deref() == Some(from) =>
        {
            *var = Some(to.to_owned());
        }
        _ => {}
    }
    p.parts_mut().into_iter().for_each(|p| rename(p, from, to));
}

/// The names of the first or the last node of every walk that `p` matches,
/// and whether `p` matches walks of that node alone: node patterns side by
/// side match one node.
fn side(p: &Pat, last: bool) -> (BTreeSet<&String>, bool) {
    match p {
        Pat::Node(e) => (e.var.iter().collect(), true),
        Pat::Group { body, .. } => side(body, last),
        Pat::Concat(xs) => {
            let mut names = BTreeSet::new();
            for i in 0..xs.len() {
                let x = &xs[if last { xs.len() - 1 - i } else { i }];
                let (more, node) = side(x, last);
                names.extend(more);
                if !node {
                    return (names, false);
                }
            }
            (names, true)
        }
        Pat::Union(_, xs) => {
            let sides: Vec<_> = xs.iter().map(|x| side(x, last)).collect();
            let in_all = |v: &&String| sides.iter().all(|(names, _)| names.contains(*v));
            let names = sides[0].0.iter().copied().filter(in_all).collect();
            (names, sides.iter().all(|(_, node)| *node))
        }
        Pat::Edge(..) | Pat::Opt(_) | Pat::Quant(..) | Pat::Simplified(..) => {
            (BTreeSet::new(), false)
        }
    }
}

/// The names of each node that lies between two parts of `p`, in order; the
/// parts of a union, a question mark or a quantifier are not looked into.
fn places<'p>(p: &'p Pat, out: &mut Vec<BTreeSet<&'p String>>) {
    match p {
        Pat::Group { body, .. } => places(body, out),
        Pat::Concat(xs) => {
            let mut here = BTreeSet::new();
            for x in xs {
                let (names, node) = side(x, false);
                here.extend(names);
                if !node {
                    out.push(here);
                    places(x, out);
                    here = side(x, true).0;
                }
            }
            out.push(here);
        }
        _ => {}
    }
}

/// The variables that name an end node of every walk that `p` matches, also
/// at another place: in `(a)-[]->(b)(x)-[]->(b)`, `x` is the last node. A
/// selection chooses among the paths of one pair of end nodes, so a variable
/// that always equals an end node cannot change the choice when it is shared.
pub(super) fn ends(p: &Pat) -> BTreeSet<&String> {
    let mut names = side(p, false).0;
    names.extend(side(p, true).0);
    let mut nodes = Vec::new();
    places(p, &mut nodes);
    loop {
        let before = names.len();
        for n in nodes
            .iter()
            .filter(|n| !n.is_disjoint(&names))
            .cloned()
            .collect::<Vec<_>>()
        {
            names.extend(n);
        }
        if names.len() == before {
            return names;
        }
    }
}

/// Whether the path patterns keep the rules of the declarations, and match a
/// bounded number of walks unless one is chosen. The nodes `bound` are those
/// of earlier clauses.
pub(crate) fn right(rules: &Rules, paths: &[Path], bound: &[String]) -> bool {
    let repeats = rules.repeats();
    let mut seen = Decls::new();
    let bound_nodes = bound.iter().map(|v| (v.clone(), (Kind::Node, Degree::One)));
    seen.extend(bound_nodes);
    for p in paths {
        let Some(rich) = &p.rich else {
            continue;
        };
        let (own, pat) = (rules.prefix(p), &rich.1);
        if rules.keep.is_some() && !rich.0.none() {
            return false;
        }
        let Some(mut decls) = pat.decls(repeats) else {
            return false;
        };
        if !pat.proceeds() || repeats && own.walk() && !own.selective() && pat.endless() {
            return false;
        }
        if let Some(v) = &p.var
            && decls.insert(v.clone(), (Kind::Path, Degree::One)).is_some()
        {
            return false;
        }
        for (v, d) in decls {
            if let Some(before) = seen.get(&v) {
                let element = d.0 == Kind::Node || d.0 == Kind::Edge && repeats;
                if !element || d.1 != Degree::One || *before != d {
                    return false;
                }
            }
            seen.insert(v, d);
        }
    }
    true
}

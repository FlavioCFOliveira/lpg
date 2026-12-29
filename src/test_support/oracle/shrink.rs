//! Shrinking of a failing statement and its graph (rmp #467).
//!
//! Greedy delta debugging, as the reducers of SQLancer
//! (`src/sqlancer/StatementReducer.java`, `ASTBasedReducer.java` @
//! `a513c87`, MIT, studied only): try each smaller form, keep the first that
//! fails in the same way, and start again until none does.

use std::ops::Range;

use super::ast::{Clause, Dialect, Element, Expr, Order, Query, Return, Step, When, print};
use super::eval::Graph;
use super::r#gen::Statement;
use super::path::{Prefix, Rules};
use super::path_gen::right;
use crate::types::Value;

/// The size of a statement, which every step makes smaller.
fn size(q: &Query) -> usize {
    format!("{q:?}").len()
}

/// The smaller forms of an expression: its parts, and constants.
fn simpler(e: &Expr) -> Vec<Expr> {
    if matches!(e, Expr::Lit(Value::Null, false)) {
        return vec![];
    }
    let mut out: Vec<Expr> = e.children().into_iter().cloned().collect();
    match e {
        Expr::Lit(v, true) => out.push(Expr::Lit(v.clone(), false)),
        Expr::Lit(Value::List(l), _) => {
            for i in 0..l.len() {
                let mut l = l.to_vec();
                l.remove(i);
                out.push(Expr::Lit(Value::List(l.into()), false));
            }
        }
        Expr::List(xs) | Expr::Coalesce(xs)
            if xs.len() > 1 + usize::from(matches!(e, Expr::Coalesce(_))) =>
        {
            for i in 0..xs.len() {
                let mut xs = xs.clone();
                xs.remove(i);
                out.push(match e {
                    Expr::List(_) => Expr::List(xs),
                    _ => Expr::Coalesce(xs),
                });
            }
        }
        Expr::Case(ws, other) => {
            for i in 0..ws.len() {
                if ws.len() > 1 {
                    let mut ws = ws.clone();
                    ws.remove(i);
                    out.push(Expr::Case(ws, other.clone()));
                }
            }
            if other.is_some() {
                out.push(Expr::Case(ws.clone(), None));
            }
        }
        Expr::Switch(x, ws, other) => {
            for i in 0..ws.len() {
                if ws.len() > 1 {
                    let mut ws = ws.clone();
                    ws.remove(i);
                    out.push(Expr::Switch(x.clone(), ws, other.clone()));
                }
                for j in 0..ws[i].0.len() {
                    if ws[i].0.len() > 1 {
                        let mut ws = ws.clone();
                        ws[i].0.remove(j);
                        out.push(Expr::Switch(x.clone(), ws, other.clone()));
                    }
                }
            }
            if ws
                .iter()
                .all(|(t, _)| t.iter().all(|t| matches!(t, When::IsNull(_))))
            {
                out.push(Expr::Lit(Value::Null, false));
            }
        }
        // Its expressions are reached by the walk over the statement.
        Expr::Exists(q) => out.extend(edits(q).into_iter().map(|q| Expr::Exists(Box::new(q)))),
        Expr::Scalar(q) => out.extend(edits(q).into_iter().map(|q| Expr::Scalar(Box::new(q)))),
        Expr::Table(q) => out.extend(edits(q).into_iter().map(|q| Expr::Table(Box::new(q)))),
        Expr::Rows(q) => out.extend(edits(q).into_iter().map(|q| Expr::Rows(Box::new(q)))),
        _ => {}
    }
    for v in [
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::Int(1),
    ] {
        let lit = Expr::Lit(v, false);
        if *e != lit {
            out.push(lit);
        }
    }
    out
}

/// `q` without the column `n` in every operand of the set operators of its
/// clauses `part`, which must have the same columns.
fn without_column(q: &Query, part: Range<usize>, n: usize) -> Option<Query> {
    let mut x = q.clone();
    for c in &mut x.clauses[part] {
        if let Clause::Braces(body) = c {
            **body = without_column(body, 0..body.clauses.len(), n)?;
        }
        if let Clause::Return(r) = c {
            if r.items.len() <= n.max(1) {
                return None;
            }
            let (_, alias) = r.items.remove(n);
            r.page.keys.retain(|k| k.name() != Some(alias.as_str()));
        }
    }
    Some(x)
}

/// The statements that an edit of the clauses of `q` makes.
fn edits(q: &Query) -> Vec<Query> {
    let mut out = Vec::new();
    let mut with = |f: &dyn Fn(&mut Query)| {
        let mut x = q.clone();
        f(&mut x);
        out.push(x);
    };
    for i in 0..q.clauses.len() {
        with(&|x| {
            x.clauses.remove(i);
        });
        if matches!(q.clauses[i], Clause::Next(_)) && i > 0 {
            with(&|x| {
                x.clauses.drain(i - 1..=i);
            });
        }
        // The statement that ends here.
        if matches!(q.clauses[i], Clause::Next(_)) {
            with(&|x| x.clauses.truncate(i));
        }
        match &q.clauses[i] {
            Clause::Match {
                rules,
                paths,
                cond,
                optional,
            } => {
                if *rules != Rules::default() {
                    let mut to = vec![Rules::default()];
                    if rules.only.is_some() {
                        to.push(Rules {
                            only: None,
                            ..rules.clone()
                        });
                    }
                    if rules.repeatable.is_some() && rules.keep.is_some() {
                        to.push(Rules {
                            keep: None,
                            ..rules.clone()
                        });
                        to.push(Rules {
                            repeatable: None,
                            ..rules.clone()
                        });
                    }
                    for r in to {
                        with(&|x| {
                            if let Clause::Match { rules, .. } = &mut x.clauses[i] {
                                rules.clone_from(&r);
                            }
                        });
                    }
                }
                if cond.is_some() {
                    with(&|x| {
                        if let Clause::Match { cond, .. } = &mut x.clauses[i] {
                            *cond = None;
                        }
                    });
                }
                if *optional {
                    with(&|x| {
                        if let Clause::Match { optional, .. } = &mut x.clauses[i] {
                            *optional = false;
                        }
                    });
                }
                for p in 0..paths.len() {
                    let edit = |f: &dyn Fn(&mut super::ast::Path)| {
                        let mut x = q.clone();
                        if let Clause::Match { paths, .. } = &mut x.clauses[i] {
                            f(&mut paths[p]);
                        }
                        x
                    };
                    let mut more = Vec::new();
                    more.push(edit(&|p| p.select = None));
                    more.push(edit(&|p| p.var = None));
                    if let Some(rich) = &paths[p].rich {
                        for pat in rich.1.smaller() {
                            more.push(edit(&|p| {
                                if let Some(rich) = &mut p.rich {
                                    rich.1.clone_from(&pat);
                                }
                            }));
                        }
                        let Prefix { select, mode, .. } = rich.0;
                        let plain = |select, mode| Prefix {
                            select,
                            mode,
                            noun: None,
                        };
                        for prefix in [plain(None, None), plain(select, None), plain(None, mode)] {
                            more.push(edit(&|p| {
                                if let Some(rich) = &mut p.rich {
                                    rich.0.clone_from(&prefix);
                                }
                            }));
                        }
                    }
                    if !paths[p].steps.is_empty() {
                        more.push(edit(&|p| {
                            p.steps.pop();
                        }));
                        more.push(edit(&|p| {
                            let (Step::Edge(_, _, _, n) | Step::Group(_, _, _, n)) =
                                p.steps.remove(0);
                            p.start = n;
                        }));
                    }
                    for s in 0..paths[p].steps.len() {
                        more.push(edit(&|p| match &mut p.steps[s] {
                            Step::Edge(_, _, q, _) => *q = None,
                            Step::Group(_, hops, _, _) if hops.len() > 1 => {
                                hops.pop();
                            }
                            Step::Group(..) => {}
                        }));
                    }
                    let n = paths[p].clone().elements_mut().len();
                    for e in 0..n {
                        let mut element = |f: &dyn Fn(&mut Element)| {
                            more.push(edit(&|p| f(p.elements_mut().remove(e))));
                        };
                        element(&|e| e.label = None);
                        element(&|e| e.cond = None);
                        element(&|e| e.props.clear());
                        element(&|e| e.var = None);
                    }
                    for x in more {
                        with(&|q| q.clone_from(&x));
                    }
                    if paths.len() > 1 {
                        with(&|x| {
                            if let Clause::Match { paths, .. } = &mut x.clauses[i] {
                                paths.remove(p);
                            }
                        });
                    }
                }
            }
            Clause::Let(defs) => {
                for d in 0..defs.len() {
                    with(&|x| {
                        if let Clause::Let(defs) = &mut x.clauses[i]
                            && defs.len() > 1
                        {
                            defs.remove(d);
                        }
                    });
                }
            }
            Clause::Return(r) => {
                let edit = |f: &dyn Fn(&mut Return)| {
                    let mut x = q.clone();
                    if let Clause::Return(r) = &mut x.clauses[i] {
                        f(r);
                    }
                    x
                };
                let mut more = vec![
                    edit(&|r| r.distinct = false),
                    edit(&|r| r.having = None),
                    edit(&|r| r.group = None),
                    edit(&|r| r.page.keys.clear()),
                    edit(&|r| r.page.limit = None),
                    edit(&|r| r.page.offset = None),
                ];
                if r.having.is_none() {
                    more.push(edit(&|r| r.select = false));
                }
                for n in 0..r.items.len() {
                    if r.items.len() > 1 {
                        more.push(edit(&|r| {
                            let (_, alias) = r.items.remove(n);
                            r.page.keys.retain(|k| k.name() != Some(alias.as_str()));
                        }));
                    }
                }
                for k in 0..r.page.keys.len() {
                    more.push(edit(&|r| {
                        r.page.keys.remove(k);
                    }));
                    more.push(edit(&|r| r.page.keys[k].way = Order::default()));
                }
                for x in more {
                    with(&|q| q.clone_from(&x));
                }
            }
            Clause::Order(p) => {
                for k in 0..p.keys.len() {
                    with(&|x| {
                        if let Clause::Order(p) = &mut x.clauses[i] {
                            p.keys.remove(k);
                        }
                    });
                }
            }
            Clause::For(_, _, Some(_)) => with(&|x| {
                if let Clause::For(_, _, count) = &mut x.clauses[i] {
                    *count = None;
                }
            }),
            // An operand of a set operator: the one before, or the one after.
            Clause::Op(_) => {
                let ends = |c: &Clause| matches!(c, Clause::Op(_) | Clause::Next(_));
                let after = q.clauses[i + 1..].iter().position(ends);
                let after = after.map_or(q.clauses.len(), |n| i + 1 + n);
                let mut before = q.clauses[..i].iter().rposition(ends).map_or(0, |n| n + 1);
                // The definitions belong to the statement, not to an operand.
                while matches!(q.clauses[before], Clause::Define(_)) {
                    before += 1;
                }
                for gone in [i..after, before..i + 1] {
                    with(&|x| {
                        x.clauses.drain(gone.clone());
                    });
                    // An operand that is left alone needs no braces.
                    with(&|x| {
                        x.clauses.drain(gone.clone());
                        if let Some(Clause::Braces(body)) = x.clauses.get(before) {
                            let body = body.clauses.clone();
                            x.clauses.splice(before..=before, body);
                        }
                    });
                }
            }
            Clause::Call {
                optional,
                scope,
                body,
            } => {
                if *optional {
                    with(&|x| {
                        if let Clause::Call { optional, .. } = &mut x.clauses[i] {
                            *optional = false;
                        }
                    });
                }
                if scope.is_some() {
                    with(&|x| {
                        if let Clause::Call { scope, .. } = &mut x.clauses[i] {
                            *scope = None;
                        }
                    });
                }
                for n in 0..scope.as_ref().map_or(0, Vec::len) {
                    with(&|x| {
                        if let Clause::Call {
                            scope: Some(vars), ..
                        } = &mut x.clauses[i]
                        {
                            vars.remove(n);
                        }
                    });
                }
                for b in smaller(body) {
                    with(&|x| {
                        if let Clause::Call { body, .. } = &mut x.clauses[i] {
                            (**body).clone_from(&b);
                        }
                    });
                }
            }
            Clause::Braces(body) => {
                // Without the braces, unless it is an operand.
                let op = |c: Option<&Clause>| matches!(c, Some(Clause::Op(_)));
                if !op(q.clauses.get(i + 1)) && (i == 0 || !op(q.clauses.get(i - 1))) {
                    with(&|x| {
                        x.clauses.splice(i..=i, body.clauses.clone());
                    });
                }
                let several = |c: &Clause| matches!(c, Clause::Op(_) | Clause::Next(_));
                // An operand with one result needs no braces.
                if !body.clauses.iter().any(several) {
                    with(&|x| {
                        x.clauses.splice(i..=i, body.clauses.clone());
                    });
                }
                for b in smaller(body) {
                    with(&|x| x.clauses[i] = Clause::Braces(Box::new(b.clone())));
                    if !b.clauses.iter().any(several) {
                        with(&|x| {
                            x.clauses.splice(i..=i, b.clauses.clone());
                        });
                    }
                }
            }
            Clause::Next(Some(names)) => {
                with(&|x| x.clauses[i] = Clause::Next(None));
                for n in (0..names.len()).filter(|_| names.len() > 1) {
                    with(&|x| {
                        if let Clause::Next(Some(names)) = &mut x.clauses[i] {
                            names.remove(n);
                        }
                    });
                }
            }
            Clause::Block(body) => {
                for b in smaller(body) {
                    with(&|x| {
                        if let Clause::Block(body) = &mut x.clauses[i] {
                            (**body).clone_from(&b);
                        }
                    });
                }
            }
            Clause::Set(items) => {
                for n in 0..items.len() {
                    with(&|x| {
                        if let Clause::Set(items) = &mut x.clauses[i]
                            && items.len() > 1
                        {
                            items.remove(n);
                        }
                    });
                }
            }
            _ => {}
        }
    }
    // The statements between two `NEXT`s have columns of their own.
    let mut from = 0;
    for part in q.clauses.split(|c| matches!(c, Clause::Next(_))) {
        let range = from..from + part.len();
        from = range.end + 1;
        if part.iter().any(|c| matches!(c, Clause::Op(_))) {
            let most = part.iter().map(|c| match c {
                Clause::Return(r) => r.items.len(),
                _ => 0,
            });
            out.extend(
                (0..most.max().unwrap_or(0)).filter_map(|n| without_column(q, range.clone(), n)),
            );
        }
    }
    out
}

/// Every statement one step smaller than `q`, the largest steps first.
fn smaller(q: &Query) -> Vec<Query> {
    let mut out = edits(q);
    // Every expression of the statement, by its place in the walk.
    let mut count = 0;
    let mut forms = Vec::new();
    q.clone().walk_mut(&mut |e| {
        forms.extend(simpler(e).into_iter().map(|x| (count, x)));
        count += 1;
    });
    for (at, x) in forms {
        let mut q = q.clone();
        let mut i = 0;
        q.walk_mut(&mut |e| {
            if i == at {
                *e = x.clone();
                i = usize::MAX / 2;
            }
            i += 1;
        });
        out.push(q);
    }
    let was = size(q);
    out.retain(|x| size(x) < was && !x.clauses.is_empty());
    out
}

fn smaller_graphs(g: &Graph) -> Vec<Graph> {
    let mut out = Vec::new();
    for id in g.nodes.keys() {
        let mut x = g.clone();
        x.nodes.remove(id);
        x.edges.retain(|_, e| e.from != *id && e.to != *id);
        out.push(x);
    }
    for id in g.edges.keys() {
        let mut x = g.clone();
        x.edges.remove(id);
        out.push(x);
    }
    // A property on every element at once, then one by one.
    let mut names: Vec<&String> = g
        .nodes
        .values()
        .flat_map(|n| n.props.keys())
        .chain(g.edges.values().flat_map(|e| e.props.keys()))
        .filter(|k| *k != "uid")
        .collect();
    names.sort();
    names.dedup();
    for k in names {
        let mut x = g.clone();
        x.nodes.values_mut().for_each(|n| {
            n.props.remove(k);
        });
        x.edges.values_mut().for_each(|e| {
            e.props.remove(k);
        });
        out.push(x);
        for id in g
            .nodes
            .keys()
            .filter(|id| g.nodes[id].props.contains_key(k))
        {
            let mut x = g.clone();
            x.nodes.get_mut(id).unwrap().props.remove(k);
            out.push(x);
        }
        for id in g
            .edges
            .keys()
            .filter(|id| g.edges[id].props.contains_key(k))
        {
            let mut x = g.clone();
            x.edges.get_mut(id).unwrap().props.remove(k);
            out.push(x);
        }
    }
    for (id, n) in &g.nodes {
        for l in &n.labels {
            let mut x = g.clone();
            x.nodes.get_mut(id).unwrap().labels.remove(l);
            out.push(x);
        }
    }
    out
}

/// Whether the path patterns of `q` keep the rules of the declarations. A
/// condition that reads a variable that the shrinking removed is found when
/// the reference runs the statement.
fn declared(q: &Query, mut bound: Vec<String>) -> bool {
    (q.clauses.iter()).all(|c| match c {
        Clause::Match { rules, paths, .. } => {
            let rich = paths.iter().any(|p| p.rich.is_some());
            let is = !rich || right(rules, paths, &bound);
            bound.extend(super::eval::pattern_variables(paths));
            is
        }
        Clause::Return(_) => {
            bound.clear();
            true
        }
        Clause::Braces(body) => {
            let is = declared(body, bound.clone());
            bound.clear();
            is
        }
        Clause::Call { scope, body, .. } => {
            let inner = match scope {
                Some(vars) => vars.clone(),
                None => bound.clone(),
            };
            declared(body, inner)
        }
        Clause::Block(body) => {
            let is = declared(body, bound.clone());
            bound.extend(super::eval::query_variables(body));
            is
        }
        _ => true,
    })
}

/// Whether a `FOR` runs over a constant that is not a list, which fails in
/// GQL and is one row in Cypher.
fn scalar(q: &Query) -> bool {
    let one = |v: &Value| !matches!(v, Value::List(_) | Value::Null);
    let here = |q: &Query| {
        (q.clauses.iter()).any(|c| matches!(c, Clause::For(_, Expr::Lit(v, _), _) if one(v)))
    };
    let mut found = here(q);
    q.walk(&mut |e| {
        if let Expr::Exists(sub) | Expr::Scalar(sub) | Expr::Rows(sub) = e {
            found |= here(sub);
        }
    });
    found
}

/// The smallest graph and statement found that still fail; `fails` runs
/// them, and is called at most `tries` times.
pub(crate) fn shrink(
    mut g: Graph,
    mut s: Statement,
    mut tries: usize,
    fails: &mut dyn FnMut(&Graph, &Statement) -> bool,
) -> (Graph, Statement) {
    loop {
        let mut progress = false;
        'statement: loop {
            for query in smaller(&s.query) {
                // Some edits leave a statement that GQL cannot write, or a
                // failure of another kind in the place of the one drawn.
                if print(&query, Dialect::Gql).is_err()
                    || (scalar(&query) && !scalar(&s.query))
                    || !declared(&query, vec![])
                {
                    continue;
                }
                if tries == 0 {
                    return (g, s);
                }
                tries -= 1;
                let x = Statement {
                    query,
                    risky: s.risky,
                };
                if fails(&g, &x) {
                    s = x;
                    progress = true;
                    continue 'statement;
                }
            }
            break;
        }
        'graph: loop {
            for x in smaller_graphs(&g) {
                if tries == 0 {
                    return (g, s);
                }
                tries -= 1;
                if fails(&x, &s) {
                    g = x;
                    progress = true;
                    continue 'graph;
                }
            }
            break;
        }
        if !progress {
            return (g, s);
        }
    }
}

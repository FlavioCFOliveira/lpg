//! The differential runner (rmp #468): the same random graphs and
//! statements on lpg, on the reference evaluator and on Neo4j. It validates
//! the evaluator, which is this project's own work, by an engine that is
//! not.
//!
//! It runs only with `LPG_ORACLE_NEO4J`; `.config/differential.sh` starts
//! the container and sets it.

use std::collections::BTreeMap;

use super::ast::{
    Agg, Clause, Dialect, Dir, Element, Expr, Op, Page, Path, Query, Return, SetItem, Step,
    holds_numeric, print,
};
use super::eval::{Answer, Cell, Fault, Got, Graph, Ruling, holds_element};
use super::r#gen::{Gen, Statement, graph};
use super::neo4j::Neo4j;
use super::path::Rules;
use super::run::{
    Lpg, Outcome, Verdict, check, describe, expected, extra, graph_difference, writes,
};
use super::shrink::shrink;
use super::tests::{GRAPHS_OF_ONE_DATABASE, finish, renewed, report};
use super::value::{COLUMNS, arithmetic, as_neo4j, as_neo4j_by_row};
use crate::api::Parameters;
use crate::test_support::env::Suppress;
use crate::test_support::r#gen::gql::{self, Effect, GqlSchema};
use crate::test_support::lpg_test;
use crate::test_support::model::{
    DEFAULT_GRAPH_PATH, GraphModel, ModelEdge, ModelGraph, ModelNode, same_rows,
};
use crate::test_support::random::TestContext;
use crate::types::Value;

/// How much wider than the reference's bounds a float aggregate of Neo4j
/// may be: it updates a mean where lpg divides a sum, which doubles the
/// operations of each input.
const SLACK: f64 = 4.0;

/// What a three-way comparison found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Finding {
    /// The three agree.
    Agree,
    /// Neo4j's answer is that of the reference with Neo4j's rules for the
    /// recorded deviations ([`as_neo4j`]).
    Recorded,
    /// Neo4j's own plans of the statement disagree, and one of them gives
    /// the reference's answer.
    Plans,
    /// Not comparable.
    Known(&'static str),
    /// Neo4j's answer is not the reference's: its class and its text.
    Differs(String, String),
}

/// The answer as Neo4j may give it: the order of elements follows Neo4j's
/// identifiers, so it is no key.
fn loosened(a: &Answer) -> Answer {
    let mut a = a.clone();
    let by_element = |i: usize| {
        a.rows.iter().any(|r| match &r[i] {
            Cell::Exact(v) => holds_element(v),
            Cell::OneOf(v) => v.iter().any(holds_element),
            _ => false,
        })
    };
    if let Some(at) = a.keys.iter().position(|(i, _)| by_element(*i)) {
        a.keys.truncate(at);
    }
    a
}

/// Compares Neo4j's answer with the reference's.
fn compare(s: &Statement, want: &Answer, got: &Outcome) -> Finding {
    let want = loosened(want);
    let (what, text) = match got {
        Ok(rows) => (Got::Rows(rows), String::new()),
        // The planner may start where the walks are many.
        Err(e)
            if e.code
                .starts_with("Neo.ClientError.Transaction.TransactionTimedOut")
                || e.code == "client" && e.text.contains("too large") =>
        {
            return Finding::Known("Neo4j needs too much time or memory");
        }
        // A defect of Neo4j, not an answer.
        Err(e)
            if e.code.starts_with("Neo.DatabaseError")
                || e.text.contains("in the slot configuration of") =>
        {
            return Finding::Known("an internal error of Neo4j");
        }
        // Neo4j bounds a duration by its length in seconds, lpg each of its
        // components (TS-21).
        Err(e)
            if e.text
                .starts_with("Invalid value for duration, will cause overflow")
                // Its product is computed in nanoseconds of an INT64.
                || e.text.starts_with("Can not multiply duration")
                    && e.text.ends_with("without causing overflow.") =>
        {
            return Finding::Known("a duration beyond Neo4j's range");
        }
        // Before it runs: an element of `[n.w] || [n.w]` is a Boolean to
        // Neo4j's type check, which so refuses `x + 1` for it (observed).
        Err(e)
            if e.code == "Neo.ClientError.Statement.SyntaxError"
                && e.text.starts_with("Type mismatch")
                && e.text.contains("but was Boolean")
                && s.query.features().contains("concatenation") =>
        {
            return Finding::Known("Neo4j's type check of a list concatenation");
        }
        // A text that Neo4j does not accept confirms no failure of a row.
        Err(e) if e.code == "Neo.ClientError.Statement.SyntaxError" => {
            // The shrunk statement is refused for the same reason.
            let reason: Vec<&str> = e.text.split([' ', '\'', '`']).take(4).collect();
            return Finding::Differs(
                format!("refused text: {}", reason.join(" ")),
                format!("Neo4j refuses the text: {}", e.text),
            );
        }
        // Neo4j's codes are not GQLSTATUS codes, and its Query API gives no
        // row before an error.
        Err(e) => (Got::Error(None, None), format!("{} {}", e.code, e.text)),
    };
    match want.judge(&what, SLACK, &extra(s), writes(s)) {
        Ruling::Right | Ruling::Failed => Finding::Agree,
        Ruling::Free(why) => Finding::Known(why),
        Ruling::Wrong(class, why) => {
            let message: Vec<&str> = text.split([' ', '\'', '`']).take(6).collect();
            Finding::Differs(
                format!("{class} {}", message.join(" ")),
                format!("Neo4j: {text}\n  {why}"),
            )
        }
    }
}

/// Runs `s` on Neo4j, which holds `g`, and compares its rows, or the graph
/// it leaves, with the reference's.
fn judged(neo: &mut Neo4j, g: &Graph, s: &Statement) -> Finding {
    // First, so that Neo4j never gets a statement too large to evaluate.
    let want = expected(g, s);
    if let Err(Fault::Skip(why)) = want {
        return Finding::Known(why);
    }
    let mut ask = |options: &str| -> Result<(Outcome, Option<Graph>), &'static str> {
        let got = neo.run(&s.query, options)?;
        let after = (writes(s) && got.is_ok()).then(|| neo.graph());
        if after.is_some() {
            neo.load(g);
        }
        Ok((got, after))
    };
    let verdict = |want: Result<(Answer, Graph), Fault>, (got, after): &(Outcome, _)| {
        let (answer, must) = match want {
            Ok(want) => want,
            Err(Fault::Skip(why)) => return Finding::Known(why),
            Err(e) => unreachable!("an error of a row outside its row: {e:?}"),
        };
        if let Some(after) = after
            && !answer.fails()
            && let Some(why) = graph_difference(after, &must)
        {
            return Finding::Differs("graph".to_owned(), format!("Neo4j: {why}"));
        }
        compare(s, &answer, got)
    };
    let got = match ask("") {
        Ok(got) => got,
        Err(why) => return Finding::Known(why),
    };
    let found = verdict(want.clone(), &got);
    if !matches!(found, Finding::Differs(..)) {
        return found;
    }
    match verdict(as_neo4j(|| expected(g, s)), &got) {
        Finding::Agree => return Finding::Recorded,
        Finding::Known(why) => return Finding::Known(why),
        _ => {}
    }
    if writes(s) {
        match verdict(as_neo4j_by_row(|| expected(g, s)), &got) {
            Finding::Agree => return Finding::Recorded,
            Finding::Known(why) => return Finding::Known(why),
            _ => {}
        }
    }
    // Two defects of Neo4j 2026.09.0, each absent from another of its own
    // plans: a selective path pattern planned from one pair of end nodes to
    // the other loses the paths that end where they start, and a pattern
    // sees what the statement writes.
    let selective =
        (s.query.features().iter()).any(|f| f.starts_with("ANY ") || f.contains("SHORTEST"));
    let mut options = Vec::new();
    if selective {
        options.push("statefulShortestPlanningMode=all_if_possible");
    }
    if writes(s) {
        options.push("updateStrategy=eager");
    }
    if !options.is_empty()
        && let Ok(got) = ask(&options.join(" "))
        && let Finding::Agree | Finding::Recorded = verdict(want.clone(), &got)
    {
        return Finding::Plans;
    }
    // Its plan may have been made for another graph. Above an `OPTIONAL
    // MATCH` of several path patterns, such a plan gives NULL for the constant
    // `1`; another computes the sort key `1 / 0` where there is no row.
    if let Ok(got) = ask("replan=force")
        && let Finding::Agree = verdict(want.clone(), &got)
    {
        return Finding::Plans;
    }
    // Under a DISTINCT, Neo4j 2026.09.0 leaves a pattern whose variables
    // are not read out of an `OPTIONAL MATCH`, also when that pattern
    // matches nothing and so decides the answer.
    if several_optional(&s.query) {
        let every = Statement {
            query: without_distinct(&s.query),
            risky: s.risky,
        };
        let want = expected(g, &every);
        let got = neo.run(&every.query, "");
        if writes(s) {
            neo.load(g);
        } else if let Ok(got) = got
            && let Ok((want, _)) = want
            && matches!(compare(&every, &want, &got), Finding::Agree)
        {
            return Finding::Plans;
        }
    }
    // Neo4j does not evaluate a definition that nothing reads: its answer
    // must be that of the statement without it.
    let read = Statement {
        query: without_unread(&s.query),
        risky: s.risky,
    };
    if got.0.is_ok()
        && read.query != s.query
        && matches!(verdict(expected(g, &read), &got), Finding::Agree)
    {
        return Finding::Known("Neo4j does not evaluate a definition that nothing reads");
    }
    // A defect: it takes `count(e.k)` over every edge from its count store,
    // which holds the number of edges and not of their properties (observed).
    let elements = Statement {
        query: with_elements_counted(&s.query),
        risky: s.risky,
    };
    if elements.query != s.query && matches!(verdict(expected(g, &elements), &got), Finding::Agree)
    {
        return Finding::Known("Neo4j counts the edges, not their properties");
    }
    // It joins the literal factors of a product, `(d * 2.5) * 2.7` into
    // `d * 6.75`: a duration then has other days (observed; rmp #665).
    let joined = Statement {
        query: with_factors_joined(&s.query),
        risky: s.risky,
    };
    if joined.query != s.query && matches!(verdict(expected(g, &joined), &got), Finding::Agree) {
        return Finding::Known("Neo4j joins the literal factors of a product");
    }
    // It evaluates adjacent filters in an order of its own, so a row that
    // one of them removes may not fail in another.
    let turned = Statement {
        query: with_filters_turned(&s.query),
        risky: s.risky,
    };
    if matches!(verdict(expected(g, &turned), &got), Finding::Agree)
        || got.0.is_ok()
            && matches!(
                verdict(as_neo4j(|| expected(g, &turned)), &got),
                Finding::Known(COLUMNS)
            )
    {
        return Finding::Known("Neo4j evaluates adjacent filters in another order");
    }
    // Its operator `Top` reads all rows also for a limit of 0, and `Skip`
    // those of the offset (`TopPipe.scala`, `SkipPipe.scala`, Neo4j @
    // eccd584a, studied only).
    if got.0.is_err()
        && above_empty_pages(&s.query).into_iter().any(|query| {
            let all = Statement {
                query,
                risky: s.risky,
            };
            matches!(verdict(expected(g, &all), &got), Finding::Agree)
        })
    {
        return Finding::Known("Neo4j reads the rows below a LIMIT 0 with an order or an offset");
    }
    found
}

/// `q` with one literal factor, the last, in each product of one value and
/// several literals. A literal that is written as a parameter is a value.
fn with_factors_joined(q: &Query) -> Query {
    fn literal(e: &Expr) -> Option<&Value> {
        match e {
            Expr::Lit(v @ (Value::Int(_) | Value::Float(_)), false) => Some(v),
            _ => None,
        }
    }
    /// The value and the literal of the product of these two.
    fn split(e: &Expr) -> Option<(&Expr, &Value)> {
        let Expr::Arith(Op::Mul, a, b) = e else {
            return None;
        };
        literal(b)
            .map(|v| (&**a, v))
            .or_else(|| literal(a).map(|v| (&**b, v)))
    }
    fn joined(e: &Expr) -> Option<Expr> {
        let Expr::Arith(Op::Mul, a, b) = e else {
            return None;
        };
        let ((x, first), second) = match (literal(a), literal(b)) {
            (_, Some(v)) => (split(a)?, v),
            (Some(v), _) => (split(b)?, v),
            _ => return None,
        };
        let v = arithmetic(Op::Mul, first, second).ok()?;
        let by = Box::new(Expr::Lit(v, false));
        Some(Expr::Arith(Op::Mul, Box::new(x.clone()), by))
    }
    let mut q = q.clone();
    loop {
        let mut again = false;
        q.walk_mut(&mut |e| {
            if let Some(new) = joined(e) {
                *e = new;
                again = true;
            }
        });
        if !again {
            return q;
        }
    }
}

#[test]
fn the_literal_factors_of_a_product_are_joined() {
    let lit = |f| Expr::Lit(Value::Float(f), false);
    let times = |a, b| Expr::Arith(Op::Mul, Box::new(a), Box::new(b));
    let x = || Expr::Var("x".to_owned());
    let of = |e| {
        let clauses = vec![Clause::Filter(e)];
        with_factors_joined(&Query { clauses }).clauses
    };
    let one = [Clause::Filter(times(x(), lit(6.75)))];
    assert_eq!(of(times(times(x(), lit(2.5)), lit(2.7))), one);
    assert_eq!(of(times(lit(2.7), times(lit(2.5), x()))), one);
    let three = times(times(times(x(), lit(2.0)), lit(3.0)), lit(4.0));
    assert_eq!(of(three), [Clause::Filter(times(x(), lit(24.0)))]);
    // A parameter is a value.
    let param = Expr::Lit(Value::Float(2.5), true);
    let kept = times(times(x(), param), lit(2.7));
    assert_eq!(of(kept.clone()), [Clause::Filter(kept)]);
}

/// `q` with `COUNT(v)` in the place of each `COUNT(v.k)`.
fn with_elements_counted(q: &Query) -> Query {
    let mut q = q.clone();
    q.walk_mut(&mut |e| {
        if let Expr::Agg(Agg::Count, false, x) = e
            && let Expr::Prop(v, _) = &**x
            && matches!(**v, Expr::Var(_))
        {
            *x = v.clone();
        }
    });
    q
}

/// `q` with each run of adjacent `FILTER`s in the opposite order; the
/// `WHERE` of a `MATCH` before them is the first of them.
fn with_filters_turned(q: &Query) -> Query {
    let mut q = q.clone();
    let mut run: Vec<&mut Expr> = Vec::new();
    let turn = |run: &mut Vec<&mut Expr>| {
        let turned: Vec<Expr> = run.iter().rev().map(|e| (**e).clone()).collect();
        run.drain(..).zip(turned).for_each(|(e, t)| *e = t);
    };
    for c in &mut q.clauses {
        match c {
            Clause::Filter(e) => run.push(e),
            c => {
                turn(&mut run);
                if let Clause::Match {
                    optional: false,
                    cond: Some(e),
                    ..
                } = c
                {
                    run.push(e);
                }
            }
        }
    }
    turn(&mut run);
    q
}

/// For each result of `q` with `LIMIT 0`, and an order or an offset there or
/// an order before it, the statement that ends there and returns every row.
fn above_empty_pages(q: &Query) -> Vec<Query> {
    let sorts = |c: &Clause| match c {
        Clause::Return(r) => !r.page.keys.is_empty(),
        Clause::Order(p) => !p.keys.is_empty(),
        _ => false,
    };
    let mut out = Vec::new();
    for i in 0..q.clauses.len() {
        let mut clauses = q.clauses[..=i].to_vec();
        if let Some(Clause::Return(r)) = clauses.last_mut()
            && r.page.limit == Some(0)
            && (r.page.offset.is_some()
                || !r.page.keys.is_empty()
                || q.clauses[..i].iter().any(sorts))
        {
            (r.page.offset, r.page.limit) = (None, None);
            out.push(Query { clauses });
        }
    }
    out
}

/// `q` without the `LET` definitions and the columns of an inner result that
/// no later clause names. A column stays when its result needs it: under
/// `DISTINCT`, in a group, or as the only one. An `EXISTS` reads no value
/// and no order of its subquery's result.
fn without_unread(q: &Query) -> Query {
    let mut q = q.clone();
    q.walk_mut(&mut |e| {
        if let Expr::Exists(sub) = e {
            if let Some(Clause::Return(r)) = sub.clauses.last_mut()
                && !r.items.iter().any(|(e, _)| e.aggregates())
            {
                r.page.keys.clear();
                for (e, _) in &mut r.items {
                    *e = Expr::Lit(Value::Null, false);
                }
            }
            **sub = without_unread(sub);
        }
    });
    loop {
        // As text: a NaN in the statement is not equal to itself.
        let before = format!("{q:?}");
        for i in 0..q.clauses.len() {
            let after = format!("{:?}", &q.clauses[i + 1..]);
            let named = |v: &str| after.contains(&format!("{v:?}"));
            let last = i + 1 == q.clauses.len();
            let operand = q.clauses.iter().any(|c| matches!(c, Clause::Op(_)));
            match &mut q.clauses[i] {
                Clause::Let(defs) => defs.retain(|(v, _)| named(v)),
                Clause::Return(r) if !last && !r.distinct && !operand => {
                    let grouped = r.items.iter().any(|(e, _)| e.aggregates());
                    let keys: Vec<String> = (r.page.keys.iter())
                        .map(|k| format!("{:?}", k.by))
                        .collect();
                    let mut left = r.items.len();
                    r.items.retain(|(_, v)| {
                        let keep = grouped || left == 1 || named(v) || {
                            let v = format!("{v:?}");
                            keys.iter().any(|k| k.contains(&v))
                        };
                        left -= usize::from(!keep);
                        keep
                    });
                }
                _ => {}
            }
        }
        q.clauses
            .retain(|c| !matches!(c, Clause::Let(defs) if defs.is_empty()));
        if format!("{q:?}") == before {
            return q;
        }
    }
}

/// Only what nothing reads goes, also inside an `EXISTS`, and a NaN does not
/// keep the search for it from its end.
#[test]
fn what_nothing_reads_is_left_out() {
    let result = |e: Expr, alias: &str| {
        Clause::Return(Return {
            distinct: false,
            items: vec![(e, alias.to_owned())],
            group: None,
            having: None,
            select: false,
            page: Page::default(),
        })
    };
    let var = |v: &str| Expr::Var(v.to_owned());
    let lit = |v: Value| Expr::Lit(v, false);
    let one = |v: &str, e: Expr| (v.to_owned(), e);
    let nan = || lit(Value::Float(f64::NAN));
    let exists = |e: Expr| {
        Expr::Exists(Box::new(Query {
            clauses: vec![result(e, "c")],
        }))
    };
    let q = Query {
        clauses: vec![
            Clause::Let(vec![one("a", nan()), one("b", nan()), one("d", nan())]),
            Clause::Let(vec![one("x", var("d")), one("y", exists(var("a")))]),
            result(Expr::List(vec![var("b"), var("y")]), "r"),
        ],
    };
    let want = Query {
        clauses: vec![
            Clause::Let(vec![one("b", nan())]),
            Clause::Let(vec![one("y", exists(lit(Value::Null)))]),
            result(Expr::List(vec![var("b"), var("y")]), "r"),
        ],
    };
    assert_eq!(format!("{:?}", without_unread(&q)), format!("{want:?}"));
}

#[test]
fn filters_are_turned_with_the_where_before_them() {
    let filter = |n: i64| Clause::Filter(Expr::Lit(Value::Int(n), false));
    let matching = |optional, n: i64| Clause::Match {
        optional,
        rules: Rules::default(),
        paths: vec![],
        cond: Some(Expr::Lit(Value::Int(n), false)),
    };
    let turned = |clauses| with_filters_turned(&Query { clauses }).clauses;
    assert_eq!(
        turned(vec![
            matching(false, 1),
            filter(2),
            filter(3),
            matching(true, 4),
            filter(5)
        ]),
        [
            matching(false, 3),
            filter(2),
            filter(1),
            matching(true, 4),
            filter(5)
        ]
    );
}

/// Whether an `OPTIONAL MATCH` has more than one path pattern.
fn several_optional(q: &Query) -> bool {
    q.clauses
        .iter()
        .any(|c| matches!(c, Clause::Match { optional: true, paths, .. } if paths.len() > 1))
}

/// `q` without its `DISTINCT`s.
fn without_distinct(q: &Query) -> Query {
    let mut q = q.clone();
    for c in &mut q.clauses {
        if let Clause::Return(r) = c {
            r.distinct = false;
        }
    }
    q.walk_mut(&mut |e| {
        if let Expr::Agg(_, distinct, _) = e {
            *distinct = false;
        }
    });
    q
}

/// The shrunk form of a statement on which Neo4j differs.
fn reduced(neo: &mut Neo4j, g: Graph, s: Statement, class: &str) -> String {
    let drawn = print(&s.query, Dialect::Cypher).unwrap().0;
    let mut loaded = g.clone();
    let (g, s) = shrink(g, s, 1_500, &mut |g, s| {
        if *g != loaded {
            neo.load(g);
            loaded = g.clone();
        }
        matches!(judged(neo, g, s), Finding::Differs(c, _) if c == class)
    });
    neo.load(&g);
    let Finding::Differs(_, why) = judged(neo, &g, &s) else {
        panic!(
            "the shrunk statement no longer differs: {}",
            describe(&g, &s)
        );
    };
    format!(
        "{why}\n{}\n  Cypher: {:?}\n  drawn as: {drawn}",
        describe(&g, &s),
        print(&s.query, Dialect::Cypher).unwrap().0
    )
}

/// Compares `graphs` graphs of `statements` statements each.
fn three_ways(ctx: &mut TestContext, graphs: usize, statements: usize, keep: usize) {
    let Some(mut neo) = Neo4j::from_env() else {
        println!("LPG_ORACLE_NEO4J is not set: nothing to compare with");
        return;
    };
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let rt = ctx.runtime();
    let db = rt.block_on(ctx.new_database());
    let mut lpg = Lpg::new(&rt, db, &Graph::default());
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    // The agreements on a statement with each construct.
    let mut agreed: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong: Vec<String> = Vec::new();
    'graphs: for n in 0..graphs {
        if n > 0 && n % GRAPHS_OF_ONE_DATABASE == 0 {
            lpg = renewed(ctx, &rt, lpg);
        }
        let mut g = graph(ctx.rng()).without("bs").without("n");
        for e in g.edges.values_mut() {
            e.directed = true;
        }
        neo.load(&g);
        lpg.load(&rt, &g);
        for i in 0..statements {
            // Many draws hold a construct that Cypher lacks.
            let s = loop {
                let s = if i % 5 == 4 {
                    Gen::write_shared(ctx.rng())
                } else if i % 5 == 3 {
                    Gen::failing(ctx.rng())
                } else if i % 5 == 0 {
                    // With the constructs that only a translation gives.
                    Gen::read(ctx.rng())
                } else {
                    Gen::read_shared(ctx.rng())
                };
                if print(&s.query, Dialect::Cypher).is_ok() {
                    break s;
                }
            };
            let ours = check(&rt, &lpg, &g, &s);
            let theirs = judged(&mut neo, &g, &s);
            let what = if writes(&s) { "graphs" } else { "rows" };
            let key = match (&ours, &theirs) {
                (Verdict::Wrong(..), Finding::Agree) => {
                    "Neo4j agrees with the reference, lpg does not".to_owned()
                }
                (Verdict::Wrong(..), _) => "lpg differs".to_owned(),
                (Verdict::Failed | Verdict::Early(_), Finding::Agree) => {
                    "three agree on a failure".to_owned()
                }
                (_, Finding::Agree) => format!("three agree on {what}"),
                (_, Finding::Recorded) => format!("Neo4j differs as recorded: {what}"),
                (_, Finding::Plans) => "Neo4j's plans disagree".to_owned(),
                (_, Finding::Known(why)) => format!("not compared: {why}"),
                (_, Finding::Differs(class, _)) => format!("Neo4j differs: {class}"),
            };
            *counts.entry(key).or_default() += 1;
            if theirs == Finding::Agree {
                for f in s.query.features() {
                    *agreed.entry(f).or_default() += 1;
                }
            }
            if let Verdict::Wrong(class, _) = ours {
                let judge = &mut |rt: &_, lpg: &mut _, g: &_, s: &_| check(rt, lpg, g, s);
                wrong.push(report(&rt, &mut lpg, g.clone(), s.clone(), &class, judge));
                println!("--- lpg: {}", wrong.last().unwrap());
                lpg.load(&rt, &g);
            }
            if let Finding::Differs(class, _) = theirs {
                wrong.push(reduced(&mut neo, g.clone(), s, &class));
                println!("--- {}", wrong.last().unwrap());
                neo.load(&g);
            }
            if wrong.len() >= keep {
                break 'graphs;
            }
        }
    }
    println!("{counts:#?}agreements by construct: {agreed:#?}");
    finish(ctx, &rt, lpg);
    assert!(wrong.is_empty(), "{} differences", wrong.len());
}

lpg_test! {
    /// lpg, the reference evaluator and Neo4j return the same rows (rmp
    /// #468).
    group Nightly;
    fn the_three_engines_agree(ctx) {
        let keep = std::env::var("LPG_ORACLE_KEEP").map_or(1, |n| n.parse().unwrap());
        let graphs = ctx.at_least(10);
        three_ways(ctx, graphs, 50, keep);
    }
}

/// The Cypher text of a statement of [`gql::statement`], or why it has
/// none.
fn cypher(s: &gql::Statement) -> Result<String, &'static str> {
    if matches!(
        s.effect,
        Effect::CreateGraph { .. } | Effect::DropGraph { .. }
    ) {
        return Err("Neo4j Community has one graph");
    }
    let bytes =
        |v: &Value| matches!(v, Value::List(l) if matches!(l.first(), Some(Value::Bytes(_))));
    if s.params.values().any(holds_numeric) {
        return Err("Neo4j has no decimal and no integer above 64 bits");
    }
    if s.params.values().any(bytes) {
        return Err("Neo4j stores no list of byte strings");
    }
    // An lpg property holds a list of any points (IV011).
    let mixed = |v: &Value| match v {
        Value::List(l) => {
            let srid = |v: &Value| match v {
                Value::Point(p) => Some(p.srid().code()),
                _ => None,
            };
            l.iter().any(|x| srid(x) != srid(&l[0]))
        }
        _ => false,
    };
    if s.params.values().any(mixed) {
        return Err("Neo4j stores no list of points of several systems");
    }
    // `VALUE` is the one element of `COLLECT`; a backslash of a delimited
    // name is itself in Cypher; a date is made by a function.
    let mut text = s
        .text
        .replace("\\\\", "\\")
        .replace("CARDINALITY(COLLECT_LIST(n))", "size(collect(n))")
        .replace("NEXT YIELD u AS uid RETURN uid", "NEXT RETURN u AS uid")
        .replace(
            "DATE({epochMillis: $p0})",
            "date(datetime({epochMillis: $p0}))",
        );
    // A group variable: GQL counts its elements, Cypher the rows.
    if text.contains("]->{1}()") {
        text = text.replace("count(e)", "size(e)");
    }
    if let Some((a, b)) = text.clone().split_once("VALUE {") {
        let (b, c) = b.rsplit_once('}').unwrap();
        text = format!("{a}COLLECT {{{b}}}[0]{c}");
    }
    if let Some((a, b)) = text.clone().split_once("DATE '") {
        let (b, c) = b.split_once('\'').unwrap();
        text = format!("{a}date('{b}'){c}");
    }
    Ok(text)
}

/// Neo4j's graph as the model writes one.
fn modelled(g: &Graph) -> GraphModel {
    let uid = |id: &u64| match g.nodes[id].props["uid"] {
        Value::Int(u) => u,
        _ => unreachable!(),
    };
    let graph = ModelGraph {
        nodes: g
            .nodes
            .iter()
            .map(|(id, n)| {
                let node = ModelNode {
                    labels: n.labels.iter().cloned().collect(),
                    props: n.props.clone(),
                };
                (uid(id), node)
            })
            .collect(),
        edges: g
            .edges
            .values()
            .map(|e| ModelEdge {
                src: uid(&e.from),
                ty: e.label.clone(),
                props: e.props.clone(),
                dst: uid(&e.to),
            })
            .collect(),
    };
    let mut m = GraphModel::new();
    m.graphs.insert(DEFAULT_GRAPH_PATH.to_owned(), graph);
    m
}

lpg_test! {
    /// The graph model of the workload driver gives the rows, the refusals
    /// and the graphs of Neo4j for the statements of [`gql::statement`]
    /// (rmp #468).
    group Nightly;
    fn the_graph_model_is_that_of_neo4j(ctx) {
        let Some(mut neo) = Neo4j::from_env() else {
            println!("LPG_ORACLE_NEO4J is not set: nothing to compare with");
            return;
        };
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for _ in 0..ctx.at_least(2) {
            neo.load(&Graph::default());
            let mut schema = GqlSchema::random(ctx.rng());
            let mut model = GraphModel::new();
            for i in 1..=200 {
                let s = gql::statement(ctx.rng(), &mut schema);
                let text = match cypher(&s) {
                    Ok(text) => text,
                    Err(why) => {
                        *counts.entry(format!("not compared: {why}")).or_default() += 1;
                        continue;
                    }
                };
                let got = neo.run_text(&text, &s.params);
                let refusal = match &s.effect {
                    Effect::Error { code } => Some(*code),
                    e => model.refusal(DEFAULT_GRAPH_PATH, e),
                };
                let what = format!("{text}\n  with {:?}\n  Neo4j: {got:?}", s.params);
                match (&s.effect, refusal, &got) {
                    (_, Some(_), Err(_)) => {}
                    (_, Some(code), Ok(_)) => panic!("not refused, but the model gives {code}: {what}"),
                    (_, None, Err(_)) => panic!("refused, but the model allows it: {what}"),
                    (Effect::Read(r), None, Ok(rows)) => {
                        let want = model.answer(DEFAULT_GRAPH_PATH, r);
                        assert!(same_rows(&want, rows), "the model gives {want:?}: {what}");
                    }
                    (e, None, Ok(_)) => model.apply(DEFAULT_GRAPH_PATH, e),
                }
                *counts.entry(format!("agree: {}", s.effect.variant())).or_default() += 1;
                if i % 25 == 0 {
                    if let Some(why) = model.diff(&modelled(&neo.graph())) {
                        panic!("the graphs differ after {what}\n{why}");
                    }
                    *counts.entry("agree: whole graphs".to_owned()).or_default() += 1;
                }
            }
        }
        neo.run_text("MATCH (n) DETACH DELETE n", &Parameters::new()).unwrap();
        println!("{counts:#?}");
    }
}

/// rmp #664: Neo4j carries out the items of a `SET` item by item or row by
/// row. In the seed 3683C2309B7E6541, node 2 is the end of one row and the
/// start of another, so only the second way depends on the order of the rows.
#[test]
fn the_items_of_a_set_have_two_orders_in_neo4j() {
    let mut g = Graph::default();
    for id in [2, 4, 6] {
        g.nodes.insert(id, Default::default());
    }
    for (id, from, to) in [(101, 4, 2), (102, 4, 4), (104, 2, 6)] {
        let edge = super::eval::Edge {
            from,
            to,
            directed: true,
            label: "R".to_owned(),
            props: BTreeMap::new(),
        };
        g.edges.insert(id, edge);
    }
    let node = |v: &str| Element {
        var: Some(v.to_owned()),
        ..Element::default()
    };
    let edge = Step::Edge(Element::default(), Dir::Right, None, node("n2"));
    let item = |v: &str, x| SetItem::Prop(v.to_owned(), "j".to_owned(), Expr::Lit(x, false));
    let s = Statement {
        query: Query {
            clauses: vec![
                Clause::Match {
                    optional: false,
                    rules: Rules::default(),
                    paths: vec![Path {
                        start: node("n1"),
                        steps: vec![edge],
                        ..Path::default()
                    }],
                    cond: None,
                },
                Clause::Set(vec![item("n1", Value::Null), item("n2", Value::Int(1))]),
            ],
        },
        risky: false,
    };
    // GQL: the row of the loop assigns the property twice.
    assert!(expected(&g, &s).unwrap().0.fails());
    let (_, after) = as_neo4j(|| expected(&g, &s)).unwrap();
    assert!(after.nodes.values().all(|n| n.props["j"] == Value::Int(1)));
    let by_row = as_neo4j_by_row(|| expected(&g, &s));
    assert!(matches!(by_row, Err(Fault::Skip(_))), "{by_row:?}");
}

//! The path patterns of lpg against all matches by brute force (rmp #594).

use std::collections::{BTreeMap, BTreeSet};

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::ast::{
    Clause, Cmp, Dialect, Element, Expr, Page, Path, Quant, Query, Return, Select, print,
};
use super::eval::{Edge, Graph, Node, Reference};
use super::r#gen::{Gen, Statement, graph};
use super::path::{Mode, Pat, Prefix, Rules, Way};
use super::path_eval::{Refusal, refusals};
use super::path_gen::{small_graph, statement};
use super::run::{Lpg, MOST_MEMORY, Outcome, Verdict, describe, execute, judge, refused, resident};
use super::tests::{Through, against, rounds};
use super::value::Fault;
use crate::Parameters;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::types::Value;
use tokio::runtime::Runtime;

/// Compares lpg with every match of the pattern of `s`.
fn check(rt: &Runtime, lpg: &Lpg, g: &Graph, s: &Statement) -> Verdict {
    if let Some(v) = refused(s, || lpg.run(rt, &s.query)) {
        return v;
    }
    let small = |before: u64| {
        let now = resident();
        assert!(
            now.saturating_sub(before) < MOST_MEMORY,
            "the evaluator takes {now} MiB, after {before} MiB before: {}",
            describe(g, s)
        );
    };
    let before = resident();
    let mut r = Reference::new(g.clone());
    r.fuel = 1_500_000;
    let want = match r.run(&s.query) {
        Ok(want) => want,
        Err(Fault::Skip(why)) => return Verdict::Skipped(why),
        Err(e) => unreachable!("an error outside its row: {e:?}"),
    };
    small(before);
    let got = lpg.run(rt, &s.query);
    if !r.open {
        return judge(s, &want, &got);
    }
    let Some(prefix) = single(s) else {
        return Verdict::Skipped("a choice among paths");
    };
    let mut all = Reference::new(g.clone());
    (all.fuel, all.unselected) = (3_000_000, true);
    let before = resident();
    let all_rows = all.run(&s.query);
    small(before);
    match all_rows {
        Ok(all_rows) => chosen(s, &want, &all_rows, &got, all.most, &prefix),
        Err(_) => Verdict::Skipped("a choice among very many paths"),
    }
}

/// The prefix of the only path pattern of `s`, whose rows are its matches.
fn single(s: &Statement) -> Option<Prefix> {
    let [
        Clause::Match {
            rules,
            paths,
            cond: None,
            ..
        },
        Clause::Return(r),
    ] = s.query.clauses.as_slice()
    else {
        return None;
    };
    let path = r.items.first().map(|(e, _)| e);
    let is = matches!((path, paths.as_slice()), (Some(super::ast::Expr::Var(v)), [p]) if p.var.as_ref() == Some(v));
    is.then(|| rules.prefix(&paths[0]))
}

/// The end nodes and the length of the path in the first column of a row.
fn path_of(row: &[Value]) -> Option<((u64, u64), usize)> {
    match row.first() {
        Some(Value::Path(p)) => Some(((p[0], p[p.len() - 1]), p.len() / 2)),
        _ => None,
    }
}

/// Whether lpg chose among `all` as many paths as `want` has of each pair of
/// end nodes, of the same lengths unless any path would do.
fn chosen(
    s: &Statement,
    want: &super::eval::Answer,
    all: &super::eval::Answer,
    got: &Outcome,
    most: usize,
    prefix: &Prefix,
) -> Verdict {
    let Ok(rows) = got else {
        return judge(s, want, got);
    };
    let plain = |a: &super::eval::Answer| -> Vec<Vec<Value>> {
        (a.rows.iter())
            .map(|r| r.iter().map(|c| c.key().clone()).collect())
            .collect()
    };
    let text = |r: &Vec<Value>| format!("{r:?}");
    let mut left: BTreeMap<String, usize> = BTreeMap::new();
    for r in plain(all) {
        *left.entry(text(&r)).or_default() += 1;
    }
    for r in rows {
        if path_of(r).is_some_and(|(_, n)| n > most) {
            return Verdict::Skipped("a longer walk than was looked at");
        }
        match left.get_mut(&text(r)) {
            Some(n) if *n > 0 => *n -= 1,
            _ => {
                let why = format!("{r:?} is no match, or is given too often");
                return Verdict::Wrong("no match".to_owned(), why);
            }
        }
    }
    let any = matches!(prefix.select, Some(super::ast::Select::Any(_)));
    let count = |rows: &[Vec<Value>]| {
        let mut out: BTreeMap<(u64, u64), Vec<usize>> = BTreeMap::new();
        for (ends, n) in rows.iter().filter_map(|r| path_of(r)) {
            out.entry(ends).or_default().push(if any { 0 } else { n });
        }
        out.values_mut().for_each(|l| l.sort_unstable());
        out
    };
    let (is, must) = (count(rows), count(&plain(want)));
    if is == must {
        return Verdict::Rows;
    }
    let why = format!("the lengths by end nodes are {is:?}, not {must:?}");
    Verdict::Wrong("choice".to_owned(), why)
}

lpg_test! {
    /// lpg gives every match of a graph pattern of any form, and no other.
    fn the_matches_are_all_the_walks(ctx) {
        let graphs = rounds(ctx, 30);
        let through: Through<'_> = &|_, lpg, _| lpg;
        against(ctx, graphs, 25, &small_graph, &|rng, _| statement(rng), through, &|rt, lpg, g, s| {
            check(rt, lpg, g, s)
        });
    }
}

/// Two selections that need each other, `ALL SHORTEST (n WHERE m), ANY 1 (m WHERE n)`,
/// are refused, but not after a clause that binds the variable of one of them
/// (rmp #655, #666).
#[test]
fn selections_need_no_variable_that_is_bound_before_them() {
    let var = |v: &str| Expr::Var(v.to_owned());
    let path = |select, name: &str, cond| Path {
        select,
        start: Element {
            var: Some(name.to_owned()),
            cond,
            ..Element::default()
        },
        ..Path::default()
    };
    let matching = |only: Option<&str>, paths| Clause::Match {
        optional: false,
        rules: Rules {
            only: only.map(|v| vec![v.to_owned()]),
            ..Rules::default()
        },
        paths,
        cond: None,
    };
    let returning = |e, name: &str| {
        Clause::Return(Return {
            distinct: false,
            items: vec![(e, name.to_owned())],
            group: None,
            having: None,
            select: false,
            page: Page::default(),
        })
    };
    let query = |clauses| Query { clauses };
    let circle = matching(
        None,
        vec![
            path(Some(Select::AllShortest), "n", Some(var("m"))),
            path(Some(Select::Any(1)), "m", Some(var("n"))),
        ],
    );
    let block = Clause::Block(Box::new(query(vec![circle.clone()])));
    let subquery = query(vec![circle.clone(), returning(var("m"), "c")]);
    let result = returning(Expr::Scalar(Box::new(subquery.clone())), "c");
    let nodes = |only| matching(only, vec![path(None, "n", None), path(None, "k", None)]);
    let call = |scope: &[&str], body| Clause::Call {
        optional: false,
        scope: Some(scope.iter().map(|v| (*v).to_owned()).collect()),
        body: Box::new(body),
    };
    let n = || vec![("n".to_owned(), var("k"))];
    let gives_n = query(vec![returning(var("k"), "n")]);
    let circles = |clauses| refusals(&query(clauses));
    for refused in [
        vec![block.clone()],
        vec![result.clone()],
        vec![nodes(Some("k")), block.clone()],
        vec![nodes(None), call(&["k"], subquery.clone())],
        vec![returning(var("k"), "k"), Clause::Next(None), block.clone()],
    ] {
        assert_eq!(circles(refused), [Refusal::Circle]);
    }
    for right in [
        vec![nodes(None), block.clone()],
        vec![nodes(None), result.clone()],
        vec![nodes(Some("n")), block.clone()],
        vec![Clause::Let(n()), block.clone()],
        vec![Clause::For("n".to_owned(), var("k"), None), block.clone()],
        vec![
            Clause::For("k".to_owned(), var("k"), Some((true, "n".to_owned()))),
            block.clone(),
        ],
        // A definition is in scope also after a result.
        vec![
            Clause::Define(n()),
            returning(var("k"), "k"),
            Clause::Next(None),
            block.clone(),
        ],
        vec![nodes(None), call(&["n"], subquery)],
        vec![call(&[], gives_n.clone()), block.clone()],
        vec![Clause::Braces(Box::new(gives_n)), Clause::Next(None), block],
    ] {
        assert_eq!(circles(right), []);
    }
}

/// Every feature of the path patterns is drawn.
#[test]
fn every_form_of_a_path_pattern_is_drawn() {
    let mut rng = ChaCha8Rng::seed_from_u64(1);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut circles = 0;
    for _ in 0..3_000 {
        let s = statement(&mut rng);
        print(&s.query, Dialect::Gql).unwrap();
        seen.extend(s.query.features());
        circles += usize::from(refusals(&s.query).contains(&Refusal::Circle));
        let mut r = Reference::new(small_graph(&mut rng));
        r.fuel = 200_000;
        let end = match r.run(&s.query) {
            Ok(a) if a.rows.is_empty() => "no row",
            Ok(_) if r.open => "a choice",
            Ok(_) => "rows",
            Err(Fault::Skip(why)) => why,
            Err(_) => "an error",
        };
        *skipped.entry(end.to_owned()).or_default() += 1;
    }
    println!("{skipped:#?}");
    for code in [
        "G002",
        "G003",
        "G005",
        "G006",
        "G007",
        "G010",
        "G011",
        "G012",
        "G013",
        "G014",
        "G015",
        "G016",
        "G017",
        "G018",
        "G019",
        "G020",
        "G030",
        "G031",
        "G032",
        "G033",
        "G035",
        "G036",
        "G037",
        "G038",
        "G039",
        "G041",
        "G043",
        "G044",
        "G045",
        "G046",
        "G047",
        "G048",
        "G049",
        "G050",
        "G060",
        "G061",
        "G080",
        "G081",
        "G082",
        "GH02",
        "nested quantifier",
    ] {
        assert!(seen.contains(code), "{code} is not drawn: {seen:?}");
    }
    assert!(circles > 0, "no selections that need each other (rmp #627)");
    let rows = skipped.get("rows").copied().unwrap_or(0);
    assert!(rows > 700, "too few statements have rows: {skipped:?}");
}

/// The two evaluators of the oracle, which share only the conditions, agree.
#[test]
fn the_brute_force_agrees_with_the_nested_loops() {
    let mut rng = ChaCha8Rng::seed_from_u64(2);
    let mut compared = 0;
    for _ in 0..1_500 {
        let g = graph(&mut rng);
        let s = Gen::read(&mut rng);
        let run = |brute: bool| {
            let mut r = Reference::new(g.clone());
            r.brute = brute;
            let a = r.run(&s.query);
            (a, r.open)
        };
        let ((Ok(a), _), (Ok(b), false)) = (run(false), run(true)) else {
            continue;
        };
        let rows = |a: &super::eval::Answer| {
            let mut out: Vec<String> = a.rows.iter().map(|r| format!("{r:?}")).collect();
            out.sort();
            (out, a.faults.len())
        };
        if a.offset != 0 || a.limit.is_some() {
            continue;
        }
        assert_eq!(rows(&a), rows(&b), "{}", super::run::describe(&g, &s));
        compared += 1;
    }
    assert!(compared > 500, "{compared} statements are compared");
}

lpg_test! {
    /// Two matches are one only with the same path and the same names and
    /// operands of `|+|` at the same places. The numbers are worked out by hand from "Graph Pattern
    /// Matching in GQL and SQL/PGQ" (arXiv 2112.06217), sections 6.3 to 6.5
    /// (decisions of rmp #572).
    async fn a_reduced_path_binding_is_one_match(ctx) {
        const LOOP: &str = "INSERT (n)-[:R]->(n)";
        const CHAIN: &str = "INSERT (a)-[:R]->(b)-[:R]->(c)";
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = db.session("owner", None, None).await.unwrap();
        for (graph, patterns) in [
            (LOOP, &[
                ("(x)-[]->() | ()-[]->(x)", 2),
                ("(x)-[]->(x) | (x)-[]->()", 2),
                ("()-[]->() | ()-[]->()", 1),
                ("()-[]->() |+| ()-[]->()", 2),
                // The name after no edge, before one or after it.
                ("()-[]->*(x)-[]->*()", 3),
            ][..]),
            (CHAIN, &[
                // Three paths of no edge, two of one, one of two.
                ("()-[]->*()-[]->*()", 6),
                ("(()-[]->()){1,2}(()-[]->()){0,1}", 3),
                // Their splits: one, two and three.
                ("()-[]->*(x)-[]->*()", 10),
                // An operand of `|+|` counts with its place: on the path of
                // two edges, both edges or either one, or neither.
                ("((-[:R]-> |+| -[:S]->) | -[:R]->){2}", 4),
                // Two operands, for two paths of one edge, and at either
                // edge of the path of two.
                ("()-[]->*() (-[]-> |+| -[]->) ()-[]->*()", 8),
                ("()-[e]->*()-[f]->*()", 10),
            ]),
        ] {
            execute(&s, "MATCH (n) DETACH DELETE n", Parameters::new()).await.unwrap();
            execute(&s, graph, Parameters::new()).await.unwrap();
            for (pattern, rows) in patterns {
                let text = format!("MATCH {pattern} RETURN 1 AS one");
                let got = execute(&s, &text, Parameters::new()).await.unwrap();
                assert_eq!(got.len(), *rows, "{graph}: {text}");
            }
        }
    }
}

lpg_test! {
    /// Path patterns without a selection whose conditions read each other are
    /// matched (rmp #627; seeds A2EA36214865AFD0 and 774CD478C91A12C2). On one
    /// node without edges no operand matches, so `OPTIONAL` keeps the row.
    async fn conditions_of_the_seeds_read_each_other(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = db.session("owner", None, None).await.unwrap();
        execute(&s, "INSERT ()", Parameters::new()).await.unwrap();
        for operand in [
            "(n5)<-[ {i: n6, b: NULL}]-{2,}(), (n6) (()<-[]-()<-[ WHERE n5]-()){2,3} ()",
            "() (()-[]->()<-[]->( WHERE n2)){2} (n6), (n2)-[ {s: n6}]-{0,2}()",
        ] {
            let text = format!("MATCH () OPTIONAL {{ MATCH {operand} }} RETURN 1 AS one");
            let got = execute(&s, &text, Parameters::new()).await.unwrap();
            assert_eq!(got, [[Value::Int(1)]], "{text}");
        }
    }
}

/// `(name)`.
fn node(name: &str) -> Pat {
    Pat::Node(Element {
        var: Some(name.to_owned()),
        ..Element::default()
    })
}

/// `(<mode> <body> WHERE <a> <cmp> <b>)+`.
fn repeated(mode: Option<Mode>, body: Pat, (a, cmp, b): (Expr, Cmp, Expr)) -> Pat {
    let group = Pat::Group {
        var: None,
        mode,
        body: Box::new(body),
        cond: Some(Expr::Cmp(cmp, Box::new(a), Box::new(b))),
    };
    Pat::Quant(Box::new(group), Quant { min: 1, max: None })
}

/// `MATCH <select> (from) <middle> (to), ANY (from) RETURN <result> AS c`.
fn shared_start(select: Select, [from, to]: [&str; 2], middle: Pat, result: &str) -> Statement {
    let path = |select, pat| Path {
        rich: Some(Box::new((
            Prefix {
                select: Some(select),
                ..Prefix::default()
            },
            pat,
        ))),
        ..Path::default()
    };
    let paths = vec![
        path(select, Pat::Concat(vec![node(from), middle, node(to)])),
        path(Select::Any(1), node(from)),
    ];
    let rules = Rules::default();
    let result = Return {
        items: vec![(Expr::Var(result.to_owned()), "c".to_owned())],
        distinct: false,
        group: None,
        having: None,
        select: false,
        page: Page::default(),
    };
    Statement {
        query: Query {
            clauses: vec![
                Clause::Match {
                    optional: false,
                    rules,
                    paths,
                    cond: None,
                },
                Clause::Return(result),
            ],
        },
        risky: false,
    }
}

lpg_test! {
    /// A condition inside a selective path pattern is asked before the
    /// selection, also when it reads a name that a later path pattern
    /// declares again (rmp #627; seed 9D1E7296CF2A09FE). The rows are worked
    /// out by hand.
    fn a_name_declared_again_does_not_delay_a_condition(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let var = |v: &str| Expr::Var(v.to_owned());
        let i = |v: &str| Expr::Prop(Box::new(var(v)), "i".to_owned());
        // lpg's elements are told apart by `uid`.
        let props = |uid: u64, i: i64| {
            let of = |k: &str, v| (k.to_owned(), Value::Int(v));
            BTreeMap::from([of("uid", uid as i64), of("i", i)])
        };
        let graph = |edges: &[(u64, u64, i64)]| Graph {
            nodes: (1..=3)
                .map(|n| (n, Node { labels: BTreeSet::new(), props: props(n, 0) }))
                .collect(),
            edges: (10..)
                .zip(edges)
                .map(|(id, &(from, to, i))| {
                    let label = "S".to_owned();
                    (id, Edge { label, from, to, directed: true, props: props(id, i) })
                })
                .collect(),
        };
        let edge = |name: Option<&str>, way| {
            let var = name.map(str::to_owned);
            Pat::Edge(Element { var, ..Element::default() }, way, false)
        };
        let back = Pat::Quant(Box::new(edge(None, Way::LEFT)), Quant { min: 1, max: None });
        let cases = [
            // Two paths for each pair of ends. From 2: to 1, 2-1 and 2-2-1.
            // From 3: to 2, 3-2 and 3-2-2; to 1, 3-2-1, in one iteration or
            // in two, and 3-2-2-1, in three.
            (
                graph(&[(2, 3, 0), (2, 2, 0), (1, 2, 0)]),
                shared_start(
                    Select::Shortest(2),
                    ["n4", "n2"],
                    repeated(Some(Mode::Simple), back, (var("n4"), Cmp::Ne, var("n2"))),
                    "n4",
                ),
                vec![2, 2, 3, 3, 3, 3],
            ),
            // The edge from 1 to 2 does not meet the condition, so the
            // shortest path there goes through 3.
            (
                graph(&[(1, 2, -1), (1, 3, 1), (3, 2, 1)]),
                shared_start(
                    Select::AnyShortest,
                    ["a", "b"],
                    repeated(None, edge(Some("e"), Way::RIGHT), (i("e"), Cmp::Gt, i("a"))),
                    "b",
                ),
                vec![2, 2, 3],
            ),
        ];
        let rt = ctx.runtime();
        let db = rt.block_on(ctx.new_database());
        let mut lpg = Lpg::new(&rt, db, &Graph::default());
        for (g, s, rows) in cases {
            let what = describe(&g, &s);
            let want: Vec<String> = rows.iter().map(|n| format!("{:?}", Value::Node(*n))).collect();
            let answer = Reference::new(g.clone()).run(&s.query).unwrap();
            let mut found: Vec<String> = (answer.rows.iter())
                .map(|r| match &r[0] {
                    super::eval::Cell::Exact(v) => format!("{v:?}"),
                    other => format!("{other:?}"),
                })
                .collect();
            found.sort();
            assert_eq!(found, want, "the evaluator: {what}");
            lpg.load(&rt, &g);
            let mut found: Vec<String> = (lpg.run(&rt, &s.query).unwrap().iter())
                .map(|r| format!("{:?}", r[0]))
                .collect();
            found.sort();
            assert_eq!(found, want, "lpg: {what}");
        }
        super::tests::finish(ctx, &rt, lpg);
    }
}

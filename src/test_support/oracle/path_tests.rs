//! The path patterns of lpg against all matches by brute force (rmp #594).

use std::collections::{BTreeMap, BTreeSet};

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::ast::{Clause, Dialect, print};
use super::eval::{Graph, Reference};
use super::r#gen::{Gen, Statement, graph};
use super::path::Prefix;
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
